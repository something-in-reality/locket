//! The wasmtime host, seated twice: 012-runtime drives it from the log, 012-replay from a
//! fixture tape. One linker, one grant boundary, one WASI floor — frozen clocks, seeded random,
//! nothing ambient — so an app's behavior is a function of its events in both seats.

pub mod database;
pub mod messaging;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use event_log::Event;
use rand::SeedableRng;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::manifest::Role;
use database::Connector;
use messaging::HostMessage;

/// The epoch advances every tick; a handle that runs past `EPOCH_TICK * HANDLE_TIMEOUT_TICKS`
/// traps instead of wedging the loop. A frozen monotonic clock makes any guest sleep such a trap.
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
            sink: match &binding.sink {
                Sink::Log(log) => Sink::Log(log.clone()),
                Sink::Tape(tape) => Sink::Tape(tape.clone()),
            },
            produce: binding.produce.clone(),
            database: binding.database.clone(),
        }
    }
}

/// The deny floor, enforced as determinism: no filesystem, no sockets, no environment, and
/// clocks/random that answer with constants — an app that reaches for them learns nothing.
fn floor(stdout: &Stdout) -> WasiCtx {
    let mut builder = WasiCtxBuilder::new();
    match stdout {
        Stdout::Inherit => builder.inherit_stdout(),
        Stdout::Capture(pipe) => builder.stdout(pipe.clone()),
    };
    builder
        .inherit_stderr()
        .wall_clock(Frozen)
        .monotonic_clock(Frozen)
        .secure_random(rand::rngs::StdRng::seed_from_u64(0))
        .insecure_random(rand::rngs::StdRng::seed_from_u64(0))
        .insecure_random_seed(0)
        .build()
}

struct Frozen;

impl wasmtime_wasi::HostWallClock for Frozen {
    fn resolution(&self) -> Duration {
        Duration::from_secs(1)
    }
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

impl wasmtime_wasi::HostMonotonicClock for Frozen {
    fn resolution(&self) -> u64 {
        1
    }
    fn now(&self) -> u64 {
        0
    }
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// Where an app's bytes come from. v1 knows configured paths; the release fold adds a
/// content-addressed variant here without touching the host.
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
        let loaded = Component::new(engine, source.bytes()?)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("loading component {}", source.describe()))?;
        check_grants(engine, &loaded, &produce, database.as_ref())?;
        let mut linker = Linker::<State>::new(engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(anyhow::Error::from)
            .context("link wasi")?;
        App::add_to_linker::<_, HasSelf<_>>(&mut linker, |s| s)
            .map_err(anyhow::Error::from)
            .context("link capability hosts")?;
        let pre = AppPre::new(
            linker
                .instantiate_pre(&loaded)
                .map_err(anyhow::Error::from)?,
        )
        .map_err(anyhow::Error::from)
        .context("pre-instantiate")?;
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
        let app = self
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(anyhow::Error::from)
            .context("instantiate component")?;
        Ok(Instance { store, app })
    }
}

/// A world import is a claim on a grant; refuse at load the imports the grants don't cover,
/// so a misplaced app fails loudly before its first event.
fn check_grants(
    engine: &Engine,
    component: &Component,
    produce: &[String],
    database: Option<&Database>,
) -> Result<()> {
    for (import, _) in component.component_type().imports(engine) {
        if import.starts_with("spin:postgres/postgres@") && database.is_none() {
            anyhow::bail!("world imports {import} but no database role is granted");
        }
        if import.starts_with("wasi:messaging/producer@") && produce.is_empty() {
            anyhow::bail!("world imports {import} but no produce topics are granted");
        }
    }
    Ok(())
}

/// The engine every app on this host shares. Epoch interruption is the cancellation floor;
/// the caller ticks it (see `consume::run` and the harness).
pub fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config.epoch_interruption(true);
    Engine::new(&config).map_err(anyhow::Error::from)
}

/// The outcome of one delivery attempt; governs whether the offset commits.
pub enum Delivered {
    Ok,
    /// The handler returned Err, or the guest trapped: not committed.
    Failed(anyhow::Error),
}

/// A live instance of one app. Reused across events; discarded and rebuilt after a `Failed`.
pub struct Instance {
    store: Store<State>,
    app: App,
}

impl Instance {
    /// Move the event in as a message resource and drive the guest's async `handle` to
    /// completion under the concurrent ABI — one event at a time, so a replay stays a fold.
    /// Borrows the event so a failed attempt can be retried against a fresh instance. The
    /// offset and timestamp ride the message metadata — the event id apps key their rows on.
    pub async fn deliver(&mut self, event: &Event) -> Delivered {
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
            Ok(Ok(Ok(()))) => Delivered::Ok,
            Ok(Ok(Err(e))) => Delivered::Failed(anyhow!("handler returned error: {e:?}")),
            Ok(Err(trap)) | Err(trap) => Delivered::Failed(trap.into()),
        }
    }
}
