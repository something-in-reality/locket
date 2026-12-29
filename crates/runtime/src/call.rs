use std::{
    collections::BTreeMap,
    fmt::Display,
    slice,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, Method, Uri};
use http_body_util::{BodyExt, Full};
use jiff::{Timestamp, fmt::serde::timestamp::millisecond};
use locket_core::{
    AppName, Argument, Author, Batch, Command, Encoded, Event, Key, Log, Record, Request,
};
use rand::{Rng, SeedableRng, rngs::StdRng};
use serde::{Deserialize, Serialize};
use tokio::{select, time::sleep};
use wasmtime::{
    Engine, Result, Store, StoreLimits, StoreLimitsBuilder, bail,
    component::{
        Accessor, ComponentExportIndex, HasData, InstancePre, Linker, LinkerInstance,
        ResourceTable, Val,
    },
    format_err,
};
use wasmtime_wasi::{
    WasiCtx, WasiCtxView, WasiView,
    clocks::{WasiClocks, WasiClocksCtxView, WasiClocksView},
    p2::pipe::MemoryOutputPipe,
    p3::bindings::clocks::{monotonic_clock, system_clock, types},
};
use wasmtime_wasi_http::{
    Error, RequestOptions, WasiBody, WasiHttp, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks,
    WasiHttpView,
    p3::{self, bindings::ServicePre},
};

use crate::{
    Parameter, Shape, World, blob, effects,
    operations::{NOW, Operations},
};

/// The fuel that a call can use: one unit for most instructions, and about 10 s on a current
/// processor.
const LIMIT: u64 = 100_000_000_000;

/// The memory that a call can use.
const MEMORY: usize = 256 << 20;

/// The bytes that a call can print. The reason of a failure contains them.
const OUTPUT: usize = 256 << 10;

/// The fuel after which a call lets other tasks of its thread run.
const TURN: u64 = 10_000_000;

/// The time after which a call that waits compares the clocks again, one of which can be set.
const CLOCK: Duration = Duration::from_secs(60);

/// A transaction of an app, which the component computes.
pub(crate) struct Transaction<L> {
    pub(crate) log: Arc<L>,
    /// The clock of the host.
    pub(crate) now: Box<dyn Fn() -> Timestamp + Send + Sync>,
    /// The time and the seed of the call.
    pub(crate) time: Timestamp,
    pub(crate) seed: [u8; 32],
    /// What the call has read and published.
    pub(crate) batch: Mutex<Batch>,
}

/// The state of a call of an app.
pub(crate) struct State<L> {
    pub(crate) transaction: Arc<Transaction<L>>,
    pub(crate) operations: Operations,
    wasi: WasiCtx,
    http: WasiHttpCtx,
    hooks: Hooks,
    table: ResourceTable,
    limits: StoreLimits,
}

/// A web request, and what the call takes from outside of the log.
#[derive(Serialize, Deserialize)]
pub(crate) struct Visit {
    pub(crate) seed: [u8; 32],
    #[serde(with = "millisecond::required")]
    pub(crate) time: Timestamp,
    #[serde(with = "http_serde::method")]
    pub(crate) method: Method,
    #[serde(with = "http_serde::uri")]
    pub(crate) url: Uri,
    #[serde(with = "http_serde::header_map")]
    pub(crate) headers: HeaderMap,
    pub(crate) body: Bytes,
}

/// The result of a call, or why it failed, and its batch. It is `None` if the call has to begin again.
type Ended<T> = Option<(Result<T, String>, Batch)>;

impl<L: Log + 'static> State<L> {
    /// Calls `handle` for an event in a new instance.
    pub(crate) async fn handle(
        pre: &InstancePre<Self>,
        shape: &Shape,
        handle: &ComponentExportIndex,
        event: &Event,
        transaction: Transaction<L>,
    ) -> Ended<()> {
        Self::run(pre.engine(), transaction, async |store| {
            let value = event.value.as_ref().map(|value| shape.decode(value).map(Box::new));
            let arguments = [meta(event), Val::Option(value.transpose()?)];
            let instance = pre.instantiate_async(&mut *store).await?;
            let handle = instance.get_func(&mut *store, handle);
            let handle = handle.ok_or_else(|| format_err!("the component has no `handle`"))?;
            handle.call_async(store, &arguments, &mut []).await
        })
        .await
    }

    /// Calls `wasi:http/handler` for a request in a new instance, and reads the whole response.
    pub(crate) async fn respond(
        pre: &ServicePre<Self>,
        visit: &Visit,
        transaction: Transaction<L>,
    ) -> Ended<http::Response<Bytes>> {
        Self::run(pre.engine(), transaction, async |store| {
            let service = pre.instantiate_async(&mut *store).await?;
            let mut request = http::Request::new(Full::new(visit.body.clone()));
            *request.method_mut() = visit.method.clone();
            *request.uri_mut() = visit.url.clone();
            *request.headers_mut() = visit.headers.clone();
            let (request, sent) = p3::Request::from_http(store.data_mut().http().hooks, request);
            let response = store
                .run_concurrent(async |store| {
                    let response = service.handle(store, request).await?;
                    let response = response.map_err(|error| format_err!("{error:?}"))?;
                    let response =
                        store.with(|store| response.into_http(store, async { Ok(()) }))?;
                    let (head, body) = response.into_parts();
                    let body = body.collect().await?.to_bytes();
                    Ok(http::Response::from_parts(head, body))
                })
                .await?;
            drop(sent);
            response
        })
        .await
    }

    /// Runs `call` in a new store, and ends it when it has used [`LIMIT`].
    async fn run<T>(
        engine: &Engine,
        transaction: Transaction<L>,
        call: impl AsyncFnOnce(&mut Store<Self>) -> Result<T>,
    ) -> Ended<T> {
        let output = MemoryOutputPipe::new(OUTPUT);
        let mut random = StdRng::from_seed(transaction.seed);
        let operations = Operations::new(nanoseconds(transaction.time));
        let wasi = WasiCtx::builder()
            .stdout(output.clone())
            .stderr(output.clone())
            .wall_clock(operations.clone())
            .monotonic_clock(operations.clone())
            .insecure_random_seed(u128::from(random.next_u64()))
            .insecure_random(StdRng::from_rng(&mut random))
            .secure_random(random)
            .build();
        let http = WasiHttpCtx::new();
        let table = ResourceTable::new();
        let limits = StoreLimitsBuilder::new().memory_size(MEMORY).build();
        let transaction = Arc::new(transaction);
        let state = Self {
            transaction: Arc::clone(&transaction),
            operations: operations.clone(),
            wasi,
            http,
            hooks: Hooks,
            table,
            limits,
        };
        let mut store = Store::new(engine, state);
        store.limiter(|state| &mut state.limits);
        let result = async {
            store.set_fuel(LIMIT)?;
            store.fuel_async_yield_interval(Some(TURN))?;
            call(&mut store).await
        };
        let result = operations.run(result).await?;
        let batch = transaction.batch().clone();
        let output = String::from_utf8_lossy(&output.contents()).trim().to_owned();
        if !output.is_empty() {
            let app = batch.call.as_ref().map(|call| call.app.to_string());
            tracing::info!(app, "{output}");
        }
        // A panic prints its message, and then traps.
        let reason = |error: wasmtime::Error| format!("{output}\n{}", error.root_cause());
        let result = result.map_err(|error| reason(error).trim_start().to_owned());
        Some((result, batch))
    }

    /// Returns the current values of `prefix` and of the keys below it, as the call sees them.
    fn read(&self, prefix: Key) -> impl Future<Output = BTreeMap<Key, Encoded>> + Send + use<L> {
        let transaction = Arc::clone(&self.transaction);
        self.operations.start(NOW, async move {
            let page = transaction.log.read(slice::from_ref(&prefix), None).await;
            let read = page.events.into_iter().map(|event| (event.key, event.value));
            let mut values = read.collect::<BTreeMap<_, _>>();
            let mut batch = transaction.batch();
            let published = batch.events.iter().filter(|(key, _)| key.starts_with(&prefix));
            values.extend(published.map(|(key, value)| (key.clone(), value.clone())));
            batch.reads.insert(prefix);
            Some(values.into_iter().filter_map(|(key, value)| Some((key, value?))).collect())
        })
    }

    // r[app.wait]
    /// Waits until the clock of the host has the time `until`. If something that the call has read
    /// changes before, the call begins again.
    fn wait(&self, until: u64) -> impl Future<Output = ()> + Send + use<L> {
        let transaction = Arc::clone(&self.transaction);
        self.operations.start(until, async move {
            let Transaction { log, now, .. } = &*transaction;
            let time = async {
                while let left @ 1.. = until.saturating_sub(nanoseconds(now())) {
                    sleep(Duration::from_nanos(left).min(CLOCK)).await;
                }
            };
            let Batch { reads, after, .. } = transaction.batch().clone();
            let reads = reads.into_iter().collect::<Vec<_>>();
            select! {
                biased;
                () = time => Some(()),
                _ = log.read(&reads, Some(after)) => None,
            }
        })
    }
}

impl<L> Transaction<L> {
    fn batch(&self) -> MutexGuard<'_, Batch> {
        self.batch.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Returns the nanoseconds since 1970.
fn nanoseconds(time: Timestamp) -> u64 {
    time.as_nanosecond().clamp(0, u64::MAX.into()).try_into().unwrap_or_default()
}

/// Returns a linker with the imports of `world`, and no other.
pub(crate) fn linker<L: Log + 'static>(
    engine: &Engine,
    app: &AppName,
    world: &World,
    arguments: &BTreeMap<String, Argument>,
) -> Result<Linker<State<L>>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::cli::add_to_linker(&mut linker)?;
    types::add_to_linker::<_, WasiClocks>(&mut linker, WasiClocksView::clocks)?;
    system_clock::add_to_linker::<_, WasiClocks>(&mut linker, WasiClocksView::clocks)?;
    monotonic_clock::add_to_linker::<_, Waits>(&mut linker, WasiClocksView::clocks)?;
    wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
    p3::bindings::http::types::add_to_linker::<_, WasiHttp>(&mut linker, WasiHttpView::http)?;
    blob::add_to_linker(&mut linker)?;
    for (name, parameter) in &world.parameters {
        let mut instance = linker.instance(name)?;
        match (parameter, arguments.get(name)) {
            (Parameter::Setting, Some(Argument::Setting(text))) => {
                let text = text.clone();
                instance.func_wrap("get", move |_, ()| Ok((text.clone(),)))?;
            }
            (Parameter::Account, Some(Argument::Account { .. })) => {
                let (account, shape) =
                    (Request::key(format_args!("{app}/{name}")), &Shape::core()[Request::TYPE]);
                publish(&mut instance, "send", &account, shape)?;
                publish(&mut instance, "withdraw", &account, shape)?;
            }
            (Parameter::Root, Some(Argument::Root(host))) => {
                let (prefix, shape) =
                    (Command::key(format_args!("{app}/{host}")), &Shape::core()[Command::TYPE]);
                publish(&mut instance, "run", &prefix, shape)?;
                publish(&mut instance, "withdraw", &prefix, shape)?;
            }
            _ => bail!("the parameter `{name}` has no argument of its kind"),
        }
    }
    for (ty, interface) in &world.imports {
        let shape = world.publishes.get(ty).or_else(|| world.reads.get(ty));
        let shape = shape.ok_or_else(|| format_err!("`{interface}` has no functions"))?;
        let (ty, mut instance) = (Key::from(ty.as_str()), linker.instance(interface)?);
        publish(&mut instance, "publish", &ty, shape)?;
        read(&mut instance, "read", &ty, shape)?;
        read(&mut instance, "list", &ty, shape)?;
    }
    Ok(linker)
}

/// Defines the function `read` or `list` of the event type `ty`.
fn read<L: Log + 'static>(
    instance: &mut LinkerInstance<'_, State<L>>,
    name: &'static str,
    ty: &Key,
    shape: &Shape,
) -> Result<()> {
    let (ty, shape) = (ty.clone(), Arc::new(shape.clone()));
    instance.func_new_async(name, move |mut store, _, params, results| {
        let (ty, shape) = (ty.clone(), shape.clone());
        Box::new(async move {
            let [Val::String(id)] = params else { bail!("the parameter is not an id") };
            let key = below(&ty, id);
            let values = store.data_mut().read(key.clone());
            let mut values = values.await;
            results[0] = if name == "list" {
                let item = |(key, value): (Key, Encoded)| {
                    let id = Val::String(key.id());
                    Ok(Val::Tuple(vec![id, shape.decode(&value)?]))
                };
                Val::List(values.into_iter().map(item).collect::<Result<_>>()?)
            } else {
                let value = values.remove(&key).map(|value| shape.decode(&value).map(Box::new));
                Val::Option(value.transpose()?)
            };
            Ok(())
        })
    })
}

/// Defines a function that sets the value of the key `id` below `prefix`, or removes it if the
/// function has no value.
fn publish<L: Log + 'static>(
    instance: &mut LinkerInstance<'_, State<L>>,
    name: &'static str,
    prefix: &Key,
    shape: &Shape,
) -> Result<()> {
    let (prefix, shape) = (prefix.clone(), shape.clone());
    instance.func_new(name, move |mut store, _, params, _| {
        let (id, value) = match params {
            [Val::String(id)] => (id, None),
            [Val::String(id), Val::Option(value)] => (id, value.as_deref()),
            [Val::String(id), value] => (id, Some(value)),
            _ => bail!("the parameters are not an id and a value"),
        };
        let value = value.map(|value| shape.encode(value)).transpose()?;
        if let (Some(value), "send") = (&value, name) {
            effects::check(&value.decode()?)?;
        }
        store.data_mut().transaction.batch().events.insert(below(&prefix, id), value);
        Ok(())
    })
}

fn below(prefix: &Key, id: &str) -> Key {
    if id.is_empty() { prefix.clone() } else { format!("{prefix}/{id}").into() }
}

/// Returns the `meta` of an event.
fn meta(event: &Event) -> Val {
    let text = |text: &dyn Display| Val::String(text.to_string());
    let (case, value) = match &event.author {
        Author::Locket => ("locket", None),
        Author::Host(host) => ("host", Some(text(host))),
        Author::App(call, host) => ("app", Some(Val::Tuple(vec![text(&call.app), text(host)]))),
    };
    let fields = [
        ("id", Val::String(event.key.id())),
        ("position", Val::U64(event.position.into())),
        ("author", Val::Variant(case.to_owned(), value.map(Box::new))),
    ];
    Val::Record(fields.map(|(name, value)| (name.to_owned(), value)).into())
}

impl<L: Send + Sync> WasiView for State<L> {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

impl<L: Send + Sync> WasiHttpView for State<L> {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView { ctx: &mut self.http, table: &mut self.table, hooks: &mut self.hooks }
    }
}

/// Denies `wasi:http/client`, which is not linked.
struct Hooks;

impl WasiHttpHooks for Hooks {
    fn send_request(
        &mut self,
        _: http::Request<WasiBody>,
        _: Option<RequestOptions>,
        _: Transmission,
    ) -> Box<dyn Future<Output = Result<(http::Response<WasiBody>, Transmission), Error>> + Send>
    {
        Box::new(async { Err(Error::HttpRequestDenied) })
    }
}

type Transmission = Box<dyn Future<Output = Result<(), Error>> + Send>;

/// The functions of `wasi:clocks/monotonic-clock` that wait. The clock begins in 1970.
struct Waits;

impl HasData for Waits {
    type Data<'a> = WasiClocksCtxView<'a>;
}

impl<L: Log + 'static> monotonic_clock::HostWithStore<State<L>> for Waits {
    async fn wait_until(store: &Accessor<State<L>, Self>, until: u64) -> Result<()> {
        store.with(|mut store| store.data_mut().wait(until)).await;
        Ok(())
    }

    async fn wait_for(store: &Accessor<State<L>, Self>, time: u64) -> Result<()> {
        let wait = store.with(|mut store| {
            let state = store.data_mut();
            state.wait(state.operations.time().saturating_add(time))
        });
        wait.await;
        Ok(())
    }
}
