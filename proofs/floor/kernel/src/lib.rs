//! The kernel's floor on wasmtime 51: a component runs as one long-lived instance that answers
//! calls concurrently ([`Instance`]); the kernel answers `locket:proc/programs` ([`proc`]) and
//! `locket:blob/store` ([`blob`]) itself; `wasi:http` is served, routed by authority and limited to
//! a grant's hosts ([`web`]); `wasi:filesystem` and `wasi:sockets` reach what [`State`]'s
//! [`WasiCtx`] grants.

pub mod blob;
pub mod instance;
pub mod proc;
pub mod streams;
pub mod web;

pub use instance::Instance;

use wasmtime::component::{Component, HasData, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

/// The bindings of `wit/kernel.wit`: the imports the kernel's own code answers.
pub mod bindings {
    wasmtime::component::bindgen!({
        path: "../wit",
        world: "floor:kernel/kernel",
        imports: { default: store | trappable },
    });
}

/// What a component's store holds: WASI's context, its resources, and its grants.
pub struct State {
    /// `wasi:cli`, `wasi:clocks`, `wasi:random`; the preopened directories and the socket check
    /// a grant states.
    pub wasi: WasiCtx,
    pub table: ResourceTable,
    pub http: WasiHttpCtx,
    /// `wasi:http/client`: the hosts its grant lists.
    pub client: web::Client,
    /// The imported `wasi:http/handler`: the names it routes to, and the caller it names.
    pub router: web::Router,
    /// `locket:proc/programs`: the programs its grant names.
    pub programs: Vec<String>,
    /// `locket:blob/store`.
    pub blobs: blob::Blobs,
    pub limits: StoreLimits,
}

impl State {
    /// Returns the state of a component granted nothing beyond `wasi`.
    pub fn new(wasi: WasiCtx, blobs: blob::Blobs) -> State {
        State {
            wasi,
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            client: web::Client::default(),
            router: web::Router::default(),
            programs: Vec::new(),
            blobs,
            limits: StoreLimits::default(),
        }
    }

    /// Returns the view of `wasi:http` a request through the imported `wasi:http/handler` takes.
    pub fn routed(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.router,
        }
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

/// `wasi:http/types` and `wasi:http/client`: a request through the client takes the client's
/// hooks.
impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.client,
        }
    }
}

impl bindings::locket::plug::types::Host for &mut State {}

/// The kernel's own code, as the bindings' `HasData`.
pub struct Kernel;

impl HasData for Kernel {
    type Data<'a> = &'a mut State;
}

/// Returns the engine: components with the async ABI.
pub fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    Engine::new(&config)
}

/// Returns the linker of everything the floor answers: WASI 0.3, `wasi:http`'s types, client and
/// the imported handler, `locket:proc` and `locket:blob`.
pub fn linker(engine: &Engine) -> wasmtime::Result<Linker<State>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    web::add_handler_to_linker(&mut linker)?;
    bindings::Kernel::add_to_linker::<State, Kernel>(&mut linker, |state| state)?;
    Ok(linker)
}

/// Instantiates `component` in a new store of `state`, bounded by its limits, and starts its one
/// long-lived instance.
pub async fn start(
    engine: &Engine,
    linker: &Linker<State>,
    component: &Component,
    state: State,
) -> wasmtime::Result<Instance<State>> {
    let mut store = Store::new(engine, state);
    store.limiter(|state| &mut state.limits);
    let instance = linker.instantiate_async(&mut store, component).await?;
    Ok(Instance::start(store, instance))
}
