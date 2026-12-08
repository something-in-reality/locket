//! The interfaces of state on wasmtime 51, served natively: `locket:keyvalue` and
//! `locket:messaging` over a [`Log`] in memory ([`keyvalue`], [`messaging`]), `locket:blobstore`
//! over files in a directory ([`blobstore`]), and the `watcher` and `incoming-handler` exports
//! called as a topic grows ([`subscription`]). A component runs as one long-lived instance that
//! answers calls concurrently ([`Instance`]).

pub mod blobstore;
pub mod instance;
pub mod keyvalue;
pub mod log;
pub mod messaging;
pub mod streams;
pub mod subscription;

pub use blobstore::Blobstore;
pub use instance::Instance;
pub use log::Log;

use wasmtime::component::{Component, HasData, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

/// The bindings of `wit/kernel.wit`: the imports the kernel answers and the exports it calls.
pub mod bindings {
    wasmtime::component::bindgen!({
        path: "../wit",
        world: "state:kernel/kernel",
        imports: { default: trappable },
        with: {
            "locket:keyvalue/store.bucket": crate::keyvalue::Bucket,
            "locket:keyvalue/atomics.cas": crate::keyvalue::Cas,
            "locket:messaging/types.client": crate::messaging::Client,
            "locket:messaging/types.message": crate::messaging::Message,
            "locket:blobstore/container.container": crate::blobstore::Container,
        },
    });
}

/// What a component's store holds: WASI's context, its resources, the log and the blobstore.
pub struct State {
    pub wasi: WasiCtx,
    pub table: ResourceTable,
    /// The log its buckets and topics are in.
    pub log: Log,
    /// The blobstore its containers are in.
    pub blobstore: Blobstore,
    pub limits: StoreLimits,
}

impl State {
    /// Returns the state of a component granted `wasi`, reaching `log` and `blobstore`.
    pub fn new(wasi: WasiCtx, log: Log, blobstore: Blobstore) -> State {
        State {
            wasi,
            table: ResourceTable::new(),
            log,
            blobstore,
            limits: StoreLimits::default(),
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

/// Returns the linker of everything a component of state imports: WASI 0.3, `locket:keyvalue`,
/// `locket:messaging` and `locket:blobstore`.
pub fn linker(engine: &Engine) -> wasmtime::Result<Linker<State>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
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
