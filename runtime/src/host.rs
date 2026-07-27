//! The wasmtime host, seated twice: the member daemon drives it from the log, 012-replay
//! from a fixture tape. One linker, one grant boundary, one WASI floor — trapping clocks, seeded
//! random, nothing ambient — so an app's behavior is a function of its events in both seats.

pub mod database;
pub mod messaging;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use event_log::Event;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::manifest::Role;
use database::Connector;
use messaging::HostMessage;

/// The epoch advances every tick; a handle that runs past `EPOCH_TICK * HANDLE_TIMEOUT_TICKS`
/// traps instead of wedging the loop — the backstop for runaway compute (clock calls trap on
/// their own, see `deny_clocks`).
pub const EPOCH_TICK: Duration = Duration::from_millis(100);
const HANDLE_TIMEOUT_TICKS: u64 = 300; // 30s

mod bindings {
    wasmtime::component::bindgen!({
        path: ["../wit/deps/messaging", "../wit/deps/postgres", "wit"],
        world: "belmont:runtime/app",
        // The host owns the message, client, and connection resources; the guest holds handles.
        with: {
            "wasi:messaging/types@0.2.0-draft.message": super::messaging::HostMessage,
            "wasi:messaging/types@0.2.0-draft.client": super::messaging::HostClient,
            "spin:postgres/postgres@4.2.0.connection": super::database::HostConnection,
        },
        // `handle` is `async func` in the vendored text (VENDOR.md records the deviation);
        // the host lifts it through the concurrent export ABI under `run_concurrent`.
        // Sync-typed imports still run async host-side so `send` and the database can await.
        exports: { default: async },
        imports: { default: async },
    });
}
pub(crate) use bindings::spin::postgres::postgres as wit_postgres;
pub(crate) use bindings::wasi::messaging::producer as wit_producer;
pub(crate) use bindings::wasi::messaging::types as wit_types;
use bindings::{App, AppPre};

/// One observed effect, in call order. The tape is the transcript's raw material.
#[derive(Debug)]
pub enum Effect {
    Produce {
        topic: String,
        content_type: Option<String>,
        payload: Vec<u8>,
    },
    Sql {
        statement: String,
        params: Vec<String>,
        outcome: Result<SqlEffect, String>,
    },
}

#[derive(Debug)]
pub enum SqlEffect {
    Rows(usize),
    Affected(u64),
}

pub type Tape = Arc<Mutex<Vec<Effect>>>;

/// Where produced events land: the log (production) or the tape (replay). SQL executes for
/// real in both seats; the tape additionally records it.
#[derive(Clone)]
pub enum Sink {
    Log(event_log::Log),
    Tape(Tape),
}

impl Sink {
    fn tape(&self) -> Option<&Tape> {
        match self {
            Sink::Log(_) => None,
            Sink::Tape(tape) => Some(tape),
        }
    }

    pub(crate) fn record(&self, effect: Effect) {
        if let Some(tape) = self.tape() {
            tape.lock().expect("tape lock").push(effect);
        }
    }
}

/// The app's database grant: the one role `open` accepts, and how the host reaches postgres
/// already holding the credential.
pub struct Database {
    pub role: Role,
    pub connector: Connector,
}

/// Where the guest's stdout goes: the unit's stderr stream (production) or a captured pipe
/// the transcript slices (replay).
#[derive(Clone)]
pub enum Stdout {
    Inherit,
    Capture(MemoryOutputPipe),
}

/// Per-store host state: the WASI floor, the resource table, and the app's grants.
pub struct State {
    wasi: WasiCtx,
    pub(crate) table: ResourceTable,
    pub(crate) sink: Sink,
    pub(crate) produce: Arc<[String]>,
    pub(crate) database: Option<Arc<Database>>,
}

impl State {
    fn new(binding: &Binding) -> Self {
        State {
            wasi: floor(&binding.stdout),
            table: ResourceTable::new(),
            sink: binding.sink.clone(),
            produce: binding.produce.clone(),
            database: binding.database.clone(),
        }
    }
}

/// The deny floor, enforced as determinism: no filesystem, no sockets, no environment,
/// seeded random (deterministic-wasi-ctx's Pcg64Mcg — its stream, unlike StdRng's, is
/// stable across rand releases), and clocks that trap (`deny_clocks`).
fn floor(stdout: &Stdout) -> WasiCtx {
    let mut builder = WasiCtxBuilder::new();
    deterministic_wasi_ctx::add_determinism_to_wasi_ctx_builder(&mut builder);
    match stdout {
        Stdout::Inherit => builder.inherit_stdout(),
        Stdout::Capture(pipe) => builder.stdout(pipe.clone()),
    };
    builder
        .inherit_stderr()
        // The one determinism knob upstream omits: the seed wasi:random
        // hands the guest verbatim.
        .insecure_random_seed(0)
        .build()
}

/// Clock reads trap: on this floor time comes from the event, and an app that asks the
/// host for it is broken by design — the trap parks it like any poison. The ctx clock
/// traits (`HostWallClock`, `HostMonotonicClock`) are infallible, so the refusal lives in
/// the linker instead: these definitions shadow wasmtime-wasi's clock hosts, and a host
/// error is a guest trap.
fn deny_clocks(linker: &mut Linker<State>) -> Result<()> {
    use wasmtime::component::Resource;
    use wasmtime_wasi::p2::DynPollable;
    use wasmtime_wasi::p2::bindings::clocks::wall_clock::Datetime;

    fn deny<T>(call: &str) -> wasmtime::Result<T> {
        Err(wasmtime::format_err!(
            "wasi:clocks/{call}: the floor has no clock — an app's time is its event's timestamp"
        ))
    }

    linker.allow_shadowing(true);
    // These versions must be wasmtime-wasi's vendored WIT, or shadowing silently
    // becomes definition: a bumped dependency creates a *new* instance beside the
    // real clocks, `allow_shadowing` swallows it, and clocks stop trapping.
    // `a_clock_call_traps` hand-writes the same version, so it is the guard.
    let mut wall = linker.instance("wasi:clocks/wall-clock@0.2.12")?;
    wall.func_wrap("now", |_, ()| deny::<(Datetime,)>("wall-clock.now"))?;
    wall.func_wrap("resolution", |_, ()| {
        deny::<(Datetime,)>("wall-clock.resolution")
    })?;
    let mut mono = linker.instance("wasi:clocks/monotonic-clock@0.2.12")?;
    mono.func_wrap("now", |_, ()| deny::<(u64,)>("monotonic-clock.now"))?;
    mono.func_wrap("resolution", |_, ()| {
        deny::<(u64,)>("monotonic-clock.resolution")
    })?;
    mono.func_wrap("subscribe-instant", |_, (_when,): (u64,)| {
        deny::<(Resource<DynPollable>,)>("monotonic-clock.subscribe-instant")
    })?;
    mono.func_wrap("subscribe-duration", |_, (_when,): (u64,)| {
        deny::<(Resource<DynPollable>,)>("monotonic-clock.subscribe-duration")
    })?;
    linker.allow_shadowing(false);
    Ok(())
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// Where an app's bytes come from.
pub enum Source {
    Path(PathBuf),
}

impl Source {
    fn bytes(&self) -> Result<Vec<u8>> {
        match self {
            Source::Path(path) => {
                std::fs::read(path).with_context(|| format!("reading component {}", path.display()))
            }
        }
    }

    fn describe(&self) -> String {
        match self {
            Source::Path(path) => path.display().to_string(),
        }
    }
}

/// Everything one app's instances are built from: the pre-instantiated component (imports
/// resolved once, so post-trap rebuilds are cheap) and its grants.
pub struct AppHost {
    engine: Engine,
    pre: AppPre<State>,
    binding: Binding,
}

struct Binding {
    sink: Sink,
    produce: Arc<[String]>,
    database: Option<Arc<Database>>,
    stdout: Stdout,
}

impl AppHost {
    pub fn load(
        engine: &Engine,
        source: &Source,
        sink: Sink,
        produce: Vec<String>,
        database: Option<Database>,
        stdout: Stdout,
    ) -> Result<Self> {
        let loaded = lift(Component::new(engine, source.bytes()?))
            .with_context(|| format!("loading component {}", source.describe()))?;
        let mut linker = Linker::<State>::new(engine);
        lift(wasmtime_wasi::p2::add_to_linker_async(&mut linker)).context("link wasi")?;
        deny_clocks(&mut linker).context("deny clocks")?;
        // A grant is a linked host, and nothing else: `instantiate_pre` walks every
        // import and refuses each one no definition answers, so an ungranted
        // capability cannot be reached — including one nobody anticipated.
        // `types` is outside the grants: the exported `handle` takes a
        // `types.message`, so every app imports it whatever it was granted.
        lift(wit_types::add_to_linker::<_, HasSelf<_>>(
            &mut linker,
            |s| s,
        ))
        .context("link messaging types")?;
        if !produce.is_empty() {
            lift(wit_producer::add_to_linker::<_, HasSelf<_>>(
                &mut linker,
                |s| s,
            ))
            .context("link producer")?;
        }
        if database.is_some() {
            lift(wit_postgres::add_to_linker::<_, HasSelf<_>>(
                &mut linker,
                |s| s,
            ))
            .context("link database")?;
        }
        let instance = lift(linker.instantiate_pre(&loaded))
            .with_context(|| format!("linking under {}", grants(&produce, database.as_ref())))?;
        let pre = lift(AppPre::new(instance)).context("pre-instantiate")?;
        Ok(AppHost {
            engine: engine.clone(),
            pre,
            binding: Binding {
                sink,
                produce: produce.into(),
                database: database.map(Arc::new),
                stdout,
            },
        })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub async fn instantiate(&self) -> Result<Instance> {
        let mut store = Store::new(&self.engine, State::new(&self.binding));
        // Instantiation runs the component's init; give it the same deadline a handle gets.
        store.set_epoch_deadline(HANDLE_TIMEOUT_TICKS);
        let app =
            lift(self.pre.instantiate_async(&mut store).await).context("instantiate component")?;
        Ok(Instance { store, app })
    }
}

/// The app's grants as one sentence, so the linker's "no matching implementation" names the
/// capability the app lacks beside the ones it holds.
fn grants(produce: &[String], database: Option<&Database>) -> String {
    format!(
        "the app's grants — produce: {}, database: {}",
        if produce.is_empty() {
            "none".to_owned()
        } else {
            produce.join(", ")
        },
        database.map_or("none", |d| d.role.noun()),
    )
}

/// The engine every app on this host shares. Epoch interruption is the cancellation floor;
/// the caller ticks it (see `consume::run` and the harness).
pub fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config.epoch_interruption(true);
    lift(Engine::new(&config))
}

/// wasmtime's `Error` is not `std::error::Error` (trait coherence forbids the impl), so
/// anyhow's `.context` cannot attach to it directly; lift it first. One home for the cast.
fn lift<T>(result: wasmtime::Result<T>) -> Result<T> {
    result.map_err(anyhow::Error::from)
}

/// The outcome of one delivery attempt: `Ok` commits the offset, `Err` (a handler error or a
/// guest trap) leaves it uncommitted.
pub type Delivery = Result<(), anyhow::Error>;

/// A live instance of one app. Reused across events; discarded and rebuilt after an `Err`.
pub struct Instance {
    store: Store<State>,
    app: App,
}

impl Instance {
    /// Move the event in as a message resource and drive the guest's async `handle` to
    /// completion under the concurrent ABI — one event at a time, so a replay stays a fold.
    /// Borrows the event so a failed attempt can be retried against a fresh instance. The
    /// offset and timestamp ride the message metadata — the event id apps key their rows on.
    pub async fn deliver(&mut self, event: &Event) -> Delivery {
        let msg = self
            .store
            .data_mut()
            .table
            .push(HostMessage {
                topic: Some(event.topic.clone()),
                content_type: event.content_type.clone(),
                data: event.payload.clone(),
                metadata: vec![
                    ("offset".to_owned(), event.offset.to_string()),
                    ("timestamp".to_owned(), event.timestamp.to_string()),
                ],
            })
            .expect("resource table push");
        // A stuck handle trips this deadline and traps rather than hanging the host.
        self.store.set_epoch_deadline(HANDLE_TIMEOUT_TICKS);
        let handler = self.app.wasi_messaging_incoming_handler();
        match self
            .store
            .run_concurrent(async |store| handler.call_handle(store, msg).await)
            .await
        {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(e))) => Err(anyhow!("handler returned error: {e:?}")),
            Ok(Err(trap)) | Err(trap) => Err(trap.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The grant boundary is the linker's own: an import nothing granted has no
    // definition, so `instantiate_pre` refuses it by name — and the context says
    // which grants the app does hold.
    #[test]
    fn an_ungranted_import_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let component = dir.path().join("app.wat");
        std::fs::write(
            &component,
            r#"(component
              (import "spin:postgres/postgres@4.2.0"
                (instance (export "open" (func (param "address" string)))))
            )"#,
        )
        .unwrap();
        let err = AppHost::load(
            &engine().unwrap(),
            &Source::Path(component),
            Sink::Tape(Tape::default()),
            Vec::new(),
            None,
            Stdout::Inherit,
        )
        .err()
        .expect("an ungranted import must not link");
        let report = format!("{err:#}");
        assert!(report.contains("spin:postgres/postgres@4.2.0"), "{report}");
        assert!(report.contains("database: none"), "{report}");
    }

    // The floor's clock cut is a linker shadow, not a ctx clock — prove a
    // guest clock call actually traps through the shadowed definition.
    #[tokio::test]
    async fn a_clock_call_traps() {
        let engine = engine().unwrap();
        let mut linker = Linker::<State>::new(&engine);
        lift(wasmtime_wasi::p2::add_to_linker_async(&mut linker)).unwrap();
        deny_clocks(&mut linker).unwrap();
        let component = Component::new(
            &engine,
            r#"(component
              (import "wasi:clocks/monotonic-clock@0.2.12"
                (instance $mc (export "now" (func (result u64)))))
              (core func $now (canon lower (func $mc "now")))
              (core module $m
                (import "" "now" (func $now (result i64)))
                (func (export "run") (drop (call $now))))
              (core instance $i
                (instantiate $m (with "" (instance (export "now" (func $now))))))
              (func (export "run") (canon lift (core func $i "run")))
            )"#,
        )
        .unwrap();
        let binding = Binding {
            sink: Sink::Tape(Tape::default()),
            produce: Vec::new().into(),
            database: None,
            stdout: Stdout::Inherit,
        };
        let mut store = Store::new(&engine, State::new(&binding));
        store.set_epoch_deadline(HANDLE_TIMEOUT_TICKS);
        let instance = linker
            .instantiate_async(&mut store, &component)
            .await
            .unwrap();
        let run = instance
            .get_typed_func::<(), ()>(&mut store, "run")
            .unwrap();
        let trap = run.call_async(&mut store, ()).await.unwrap_err();
        assert!(
            format!("{trap:?}").contains("the floor has no clock"),
            "{trap:?}"
        );
    }
}
