//! The kernel the edge needs on wasmtime 51: a component as one long-lived instance
//! ([`Instance`]); WASI 0.3's cli, clocks, random, filesystem and sockets through [`WasiCtx`];
//! `wasi:http` served, routed by authority and sent ([`web`]); and a blob store's peer, a
//! request-and-reply interface of bytes the host routes ([`Peer`]). Nothing of TLS, HTTP serving
//! or blob storage is the kernel's.

pub mod instance;
pub mod streams;
pub mod web;

pub use instance::Instance;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use wasmtime::component::{Accessor, Component, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

/// A blob store's `edge:blobs/peer.ask`: where the host routes it.
pub type Peer = Arc<
    dyn Fn(Vec<u8>) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>> + Send + Sync,
>;

/// What a component's store holds: WASI's context, its resources, and its routes and grants.
pub struct State {
    pub wasi: WasiCtx,
    pub table: ResourceTable,
    pub http: WasiHttpCtx,
    /// `wasi:http/client`: the hosts its grant lists.
    pub client: web::Client,
    /// The imported `wasi:http/handler`: the names it routes to, and the caller it names.
    pub router: web::Router,
    /// The imported `edge:blobs/peer`.
    pub peer: Option<Peer>,
    pub limits: StoreLimits,
}

impl State {
    /// Returns the state of a component granted `wasi` alone.
    pub fn new(wasi: WasiCtx) -> State {
        State {
            wasi,
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            client: web::Client::default(),
            router: web::Router::default(),
            peer: None,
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

/// Returns the engine: components with the async ABI.
pub fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    Engine::new(&config)
}

/// Returns the linker of everything the edge's components import: WASI 0.3, `wasi:http`'s types,
/// client and handler, and `edge:blobs/peer`.
pub fn linker(engine: &Engine) -> wasmtime::Result<Linker<State>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    web::add_handler_to_linker(&mut linker)?;
    linker.instance("edge:blobs/peer")?.func_wrap_concurrent(
        "ask",
        |accessor: &Accessor<State>, (request,): (Vec<u8>,)| {
            Box::pin(async move {
                let peer = accessor.with(|mut access| access.get().peer.clone());
                let reply = match peer {
                    Some(peer) => peer(request).await,
                    None => Err("no peer is routed".to_owned()),
                };
                Ok((reply,))
            })
        },
    )?;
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
