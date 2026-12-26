use std::{
    collections::BTreeMap,
    fmt::Display,
    future::poll_fn,
    pin::pin,
    slice,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use jiff::Timestamp;
use locket_core::{AppName, Argument, Author, Batch, Encoded, Event, Key, Log, Record, Request};
use rand::{Rng, SeedableRng, rngs::StdRng};
use rustix::time::{ClockId, clock_gettime};
use wasmtime::{
    Engine, Result, Store, UpdateDeadline, bail,
    component::{
        Accessor, ComponentExportIndex, InstancePre, Linker, LinkerInstance, ResourceTable, Val,
    },
    format_err,
};
use wasmtime_wasi::{
    HostMonotonicClock, HostWallClock, WasiCtx, WasiCtxView, WasiView, p2::pipe::MemoryOutputPipe,
};
use wasmtime_wasi_http::{
    Error, RequestOptions, WasiBody, WasiHttp, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks,
    WasiHttpView,
    p3::{self, bindings::ServicePre},
};

use crate::{Parameter, Shape, World, requests};

/// The processor time that a call can use.
const LIMIT: Duration = Duration::from_secs(10);

/// The processor time after which a call lets other tasks of its thread run.
const TURN: Duration = Duration::from_millis(10);

/// The state of a call of an app: what it has read, and what it has published.
pub(crate) struct Call<L> {
    log: Arc<L>,
    batch: Batch,
    wasi: WasiCtx,
    http: WasiHttpCtx,
    hooks: Hooks,
    table: ResourceTable,
}

/// What a call takes from outside of the log.
pub(crate) struct Inputs {
    pub(crate) time: Timestamp,
    pub(crate) seed: [u8; 32],
}

/// The end of a call: its result, or why it failed, and its batch.
pub(crate) struct Ended<T> {
    pub(crate) result: Result<T, String>,
    pub(crate) batch: Batch,
}

impl<L: Log + 'static> Call<L> {
    /// Calls `handle` for an event in a new instance.
    pub(crate) async fn handle(
        pre: &InstancePre<Self>,
        (shape, handle): &(Shape, ComponentExportIndex),
        event: &Event,
        log: Arc<L>,
        batch: Batch,
    ) -> Ended<()> {
        let mut seed = [0; 32];
        seed[..8].copy_from_slice(&u64::from(event.position).to_le_bytes());
        let inputs = Inputs { time: event.time, seed };
        Self::run(pre.engine(), log, batch, inputs, async |store| {
            let value = event.value.as_ref().map(|value| shape.decode(value).map(Box::new));
            let arguments = [meta(event), Val::Option(value.transpose()?)];
            let instance = pre.instantiate_async(&mut *store).await?;
            let handle = instance.get_func(&mut *store, handle);
            let handle = handle.ok_or_else(|| format_err!("the component has no `handle`"))?;
            handle.call_async(store, &arguments, &mut []).await
        })
        .await
    }

    /// Calls `wasi:http/handler` for a request in a new instance, and reads the response to its end.
    pub(crate) async fn respond(
        pre: &ServicePre<Self>,
        request: http::Request<Bytes>,
        log: Arc<L>,
        batch: Batch,
        inputs: Inputs,
    ) -> Ended<http::Response<Bytes>> {
        Self::run(pre.engine(), log, batch, inputs, async |store| {
            let service = pre.instantiate_async(&mut *store).await?;
            let (request, sent) =
                p3::Request::from_http(store.data_mut().http().hooks, request.map(Full::new));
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
        Inputs { time, seed }: Inputs,
        call: impl AsyncFnOnce(&mut Store<Self>) -> Result<T>,
    ) -> Ended<T> {
        let output = MemoryOutputPipe::new(usize::MAX);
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
        let state = Self { log, batch, wasi, http, hooks: Hooks, table };
        let mut store = Store::new(engine, state);
        let used = Arc::new(Used::default());
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback({
            let used = used.clone();
            move |_| match used.get() {
                (total, _) if total > LIMIT => {
                    bail!("the call has used more than {} s of processor time", LIMIT.as_secs())
                }
                (_, turn) if turn > TURN => Ok(UpdateDeadline::Yield(1)),
                _ => Ok(UpdateDeadline::Continue(1)),
            }
        });
        let result = used.measure(call(&mut store)).await;
        let output = String::from_utf8_lossy(&output.contents()).trim().to_owned();
        if !output.is_empty() {
            tracing::info!(
                app = store.data().batch.app.as_ref().map(ToString::to_string),
                "{output}"
            );
        }
        // A panic prints its message, and then traps.
        let reason = |error: wasmtime::Error| format!("{output}\n{}", error.root_cause());
        let result = result.map_err(|error| reason(error).trim_start().to_owned());
        Ended { result, batch: store.into_data().batch }
    }

    /// Returns the current values of `prefix` and of the keys below it, as the call sees them.
    async fn read(store: &Accessor<Self>, prefix: Key) -> BTreeMap<Key, Encoded> {
        let log = store.with(|mut access| access.get().log.clone());
        let page = log.read(slice::from_ref(&prefix), None).await;
        let read = page.events.into_iter().map(|event| (event.key, event.value));
        let mut values = read.collect::<BTreeMap<_, _>>();
        store.with(|mut access| {
            let batch = &mut access.get().batch;
            let published = batch.events.iter().filter(|(key, _)| key.starts_with(&prefix));
            values.extend(published.map(|(key, value)| (key.clone(), value.clone())));
            batch.reads.insert(prefix);
        });
        values.into_iter().filter_map(|(key, value)| Some((key, value?))).collect()
    }
}

/// Returns a linker with the imports of `world`, and no other.
pub(crate) fn linker<L: Log + 'static>(
    engine: &Engine,
    app: &AppName,
    world: &World,
    arguments: &BTreeMap<String, Argument>,
) -> Result<Linker<Call<L>>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::cli::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)?;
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
    instance: &mut LinkerInstance<'_, Call<L>>,
    name: &'static str,
    ty: &Key,
    shape: &Shape,
) -> Result<()> {
    let (ty, shape) = (ty.clone(), Arc::new(shape.clone()));
    instance.func_new_concurrent(name, move |store, _, params, results| {
        let (ty, shape) = (ty.clone(), shape.clone());
        Box::pin(async move {
            let [Val::String(id)] = params else { bail!("the parameter is not an id") };
            let key = below(&ty, id);
            let mut values = Call::read(store, key.clone()).await;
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
    instance: &mut LinkerInstance<'_, Call<L>>,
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
            requests::check(&value.decode()?)?;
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
        Author::App(app, host) => ("app", Some(Val::Tuple(vec![text(app), text(host)]))),
    };
    let fields = [
        ("id", Val::String(event.key.id().to_owned())),
        ("position", Val::U64(event.position.into())),
        ("author", Val::Variant(case.to_owned(), value.map(Box::new))),
    ];
    Val::Record(fields.map(|(name, value)| (name.to_owned(), value)).into())
}

impl<L: Send + Sync> WasiView for Call<L> {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

impl<L: Send + Sync> WasiHttpView for Call<L> {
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

/// A clock that always returns the same time.
struct Fixed(Timestamp);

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

/// The processor time that a future has used.
#[derive(Default)]
struct Used(Mutex<Meter>);

#[derive(Default)]
struct Meter {
    before: Duration,
    /// The time of the thread at which it began to poll the future.
    since: Duration,
}

impl Used {
    /// Returns the time in total, and that since the future has been polled.
    fn get(&self) -> (Duration, Duration) {
        let meter = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let turn = thread_time().saturating_sub(meter.since);
        (meter.before + turn, turn)
    }

    async fn measure<T>(&self, future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        poll_fn(|context| {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).since = thread_time();
            let result = future.as_mut().poll(context);
            let (total, _) = self.get();
            self.0.lock().unwrap_or_else(PoisonError::into_inner).before = total;
            result
        })
        .await
    }
}

fn thread_time() -> Duration {
    clock_gettime(ClockId::ThreadCPUTime).try_into().unwrap_or_default()
}
