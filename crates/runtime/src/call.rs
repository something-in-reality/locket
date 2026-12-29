use std::{collections::BTreeMap, fmt::Display, future::ready, slice, sync::Arc, time::Duration};

use bytes::Bytes;
use http::{HeaderMap, Method, Uri};
use http_body_util::{BodyExt, Full};
use jiff::{Timestamp, fmt::serde::timestamp::millisecond};
use locket_core::{
    AppName, Argument, Author, Batch, Command, Encoded, Event, Key, Log, Record, Request,
};
use rand::{Rng, SeedableRng, rngs::StdRng};
use serde::{Deserialize, Serialize};
use wasmtime::{
    Engine, Result, Store, StoreLimits, StoreLimitsBuilder, bail,
    component::{
        Accessor, ComponentExportIndex, HasData, InstancePre, Linker, LinkerInstance,
        ResourceTable, Val,
    },
    format_err,
};
use wasmtime_wasi::{
    HostMonotonicClock, HostWallClock, WasiCtx, WasiCtxView, WasiView,
    clocks::{WasiClocks, WasiClocksCtxView, WasiClocksView},
    p2::pipe::MemoryOutputPipe,
    p3::bindings::clocks::{monotonic_clock, system_clock, types},
};
use wasmtime_wasi_http::{
    Error, RequestOptions, WasiBody, WasiHttp, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks,
    WasiHttpView,
    p3::{self, bindings::ServicePre},
};

use crate::{Parameter, Shape, World, effects};

/// The fuel that a call can use: one unit for most instructions, and about 10 s on a current
/// processor.
const LIMIT: u64 = 100_000_000_000;

/// The memory that a call can use.
const MEMORY: usize = 256 << 20;

/// The bytes that a call can print.
const OUTPUT: usize = 1 << 20;

/// The fuel after which a call lets other tasks of its thread run.
const TURN: u64 = 10_000_000;

/// The state of a call of an app: what it has read, and what it has published.
pub(crate) struct State<L> {
    log: Arc<L>,
    batch: Batch,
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

/// The end of a call: its result, or why it failed, and its batch.
pub(crate) struct Ended<T> {
    pub(crate) result: Result<T, String>,
    pub(crate) batch: Batch,
}

impl<L: Log + 'static> State<L> {
    /// Calls `handle` for an event in a new instance.
    pub(crate) async fn handle(
        pre: &InstancePre<Self>,
        (shape, handle): &(Shape, ComponentExportIndex),
        event: &Event,
        seed: [u8; 32],
        log: Arc<L>,
        batch: Batch,
    ) -> Ended<()> {
        Self::run(pre.engine(), log, batch, event.time, seed, async |store| {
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
        log: Arc<L>,
        batch: Batch,
    ) -> Ended<http::Response<Bytes>> {
        Self::run(pre.engine(), log, batch, visit.time, visit.seed, async |store| {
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
        log: Arc<L>,
        batch: Batch,
        time: Timestamp,
        seed: [u8; 32],
        call: impl AsyncFnOnce(&mut Store<Self>) -> Result<T>,
    ) -> Ended<T> {
        let output = MemoryOutputPipe::new(OUTPUT);
        let mut random = StdRng::from_seed(seed);
        let wasi = WasiCtx::builder()
            .stdout(output.clone())
            .stderr(output.clone())
            .wall_clock(Fixed(time))
            .monotonic_clock(Fixed(time))
            .insecure_random_seed(u128::from(random.next_u64()))
            .insecure_random(StdRng::from_rng(&mut random))
            .secure_random(random)
            .build();
        let http = WasiHttpCtx::new();
        let table = ResourceTable::new();
        let limits = StoreLimitsBuilder::new().memory_size(MEMORY).build();
        let state = Self { log, batch, wasi, http, hooks: Hooks, table, limits };
        let mut store = Store::new(engine, state);
        store.limiter(|state| &mut state.limits);
        let result = async {
            store.set_fuel(LIMIT)?;
            store.fuel_async_yield_interval(Some(TURN))?;
            call(&mut store).await
        };
        let result = result.await;
        let output = String::from_utf8_lossy(&output.contents()).trim().to_owned();
        if !output.is_empty() {
            let app = store.data().batch.call.as_ref().map(|call| call.app.to_string());
            tracing::info!(app, "{output}");
        }
        // A panic prints its message, and then traps.
        let reason = |error: wasmtime::Error| format!("{output}\n{}", error.root_cause());
        let result = result.map_err(|error| reason(error).trim_start().to_owned());
        Ended { result, batch: store.into_data().batch }
    }

    /// Returns the current values of `prefix` and of the keys below it, as the call sees them.
    async fn read(&mut self, prefix: Key) -> BTreeMap<Key, Encoded> {
        let page = self.log.read(slice::from_ref(&prefix), None).await;
        let read = page.events.into_iter().map(|event| (event.key, event.value));
        let mut values = read.collect::<BTreeMap<_, _>>();
        let published = self.batch.events.iter().filter(|(key, _)| key.starts_with(&prefix));
        values.extend(published.map(|(key, value)| (key.clone(), value.clone())));
        self.batch.reads.insert(prefix);
        values.into_iter().filter_map(|(key, value)| Some((key, value?))).collect()
    }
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
    monotonic_clock::add_to_linker::<_, Fixed>(&mut linker, WasiClocksView::clocks)?;
    wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
    p3::bindings::http::types::add_to_linker::<_, WasiHttp>(&mut linker, WasiHttpView::http)?;
    for (name, parameter) in &world.parameters {
        let mut instance = linker.instance(name)?;
        match (parameter, arguments.get(name)) {
            (Parameter::Setting, Some(Argument::Setting(text))) => {
                let text = text.clone();
                instance.func_wrap("get", move |_, ()| Ok((text.clone(),)))?;
            }
            (Parameter::Account, Some(Argument::Account { .. })) => {
                let (account, shape) = (
                    Key::of::<Request>(format_args!("{app}/{name}")),
                    &Shape::core()[Request::TYPE],
                );
                publish(&mut instance, "send", &account, shape)?;
                publish(&mut instance, "withdraw", &account, shape)?;
            }
            (Parameter::Root, Some(Argument::Root(host))) => {
                let (prefix, shape) = (
                    Key::of::<Command>(format_args!("{app}/{host}")),
                    &Shape::core()[Command::TYPE],
                );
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
            let mut values = store.data_mut().read(key.clone()).await;
            results[0] = if name == "list" {
                let item = |(key, value): (Key, Encoded)| {
                    let id = Val::String(key.id().to_owned());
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
        let value = value.map(|value| shape.encode(value));
        if let (Some(value), "send") = (&value, name) {
            effects::check(&value.decode()?)?;
        }
        store.data_mut().batch.events.insert(below(&prefix, id), value);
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
        ("id", Val::String(event.key.id().to_owned())),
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

/// A clock that stands still. Waiting for a time ends at once.
struct Fixed(Timestamp);

impl HasData for Fixed {
    type Data<'a> = WasiClocksCtxView<'a>;
}

impl<T> monotonic_clock::HostWithStore<T> for Fixed {
    fn wait_until(_: &Accessor<T, Self>, _: u64) -> impl Future<Output = Result<()>> + Send {
        ready(Ok(()))
    }

    fn wait_for(_: &Accessor<T, Self>, _: u64) -> impl Future<Output = Result<()>> + Send {
        ready(Ok(()))
    }
}

impl HostWallClock for Fixed {
    fn resolution(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn now(&self) -> Duration {
        self.0.duration_since(Timestamp::UNIX_EPOCH).try_into().unwrap_or_default()
    }
}

impl HostMonotonicClock for Fixed {
    fn resolution(&self) -> u64 {
        1_000_000
    }

    fn now(&self) -> u64 {
        HostWallClock::now(self).as_nanos().try_into().unwrap_or_default()
    }
}
