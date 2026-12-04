//! [`State`], what an instance's store holds, and [`Context`], what every instance of one app
//! shares.

use std::sync::Arc;

use client::identity::Name;
use wasmtime::component::ResourceTable;
use wasmtime::{Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_config::{WasiConfig, WasiConfigVariables};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

use crate::config::{App, Outgoing};
use crate::keyvalue::{Pending, Tables};
use crate::stdio::Output;

/// What every instance of one app shares: its name and grants, its settings and secrets, and the
/// runner's tables.
pub(crate) struct Context {
    pub(crate) name: Name,
    pub(crate) app: App,
    pub(crate) config: WasiConfigVariables,
    pub(crate) tables: Tables,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// What an instance's store holds: WASI's contexts, its resources, its limits, its app's
/// [`Context`], and, while a watcher handles an entry, the entries it writes.
pub(crate) struct State {
    wasi: WasiCtx,
    http: WasiHttpCtx,
    pub(crate) table: ResourceTable,
    limits: StoreLimits,
    pub(crate) context: Arc<Context>,
    pub(crate) pending: Option<Pending>,
}

impl State {
    /// Returns a store of an instance of `context`'s app, its memory bounded by the app's, which
    /// yields at each epoch; `pending` holds a watcher's writes until they are committed.
    pub(crate) fn store(
        engine: &Engine,
        context: Arc<Context>,
        pending: Option<Pending>,
    ) -> Store<State> {
        let mut wasi = WasiCtxBuilder::new();
        wasi.stdout(Output::stdout(context.name.clone()))
            .stderr(Output::stderr(context.name.clone()));
        if context.app.outgoing.contains(&Outgoing::Sockets) {
            wasi.inherit_network().allow_ip_name_lookup(true);
        }
        let state = State {
            wasi: wasi.build(),
            http: WasiHttpCtx::new(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(context.app.memory)
                .build(),
            context,
            pending,
        };
        let mut store = Store::new(engine, state);
        store.limiter(|state| &mut state.limits);
        store.epoch_deadline_async_yield_and_update(1);
        store
    }

    /// Returns the app's settings and secrets, as `wasi:config/store` reads them.
    pub(crate) fn config(&mut self) -> WasiConfig<'_> {
        WasiConfig::from(&self.context.config)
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

impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            hooks: wasmtime_wasi_http::default_hooks(),
            table: &mut self.table,
            ctx: &mut self.http,
        }
    }
}
