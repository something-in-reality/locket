//! The wasmtime host: loads one app component and delivers a log event into its wasi:messaging
//! `incoming-handler`. The host owns the `message` resource and never decodes — it relays bytes and
//! metadata. A trapped instance is thrown away and rebuilt (see `consume`), so nothing here retains a
//! poisoned store.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use event_log::Event;
use wasmtime::component::{Component, HasSelf, Linker, Resource, ResourceTable};
use wasmtime::{Config, Engine, Store};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

/// The epoch advances every tick; a handle that runs past `EPOCH_TICK * HANDLE_TIMEOUT_TICKS` traps
/// instead of wedging the consume loop.
pub const EPOCH_TICK: Duration = Duration::from_millis(100);
const HANDLE_TIMEOUT_TICKS: u64 = 300; // 30s

mod bindings {
    wasmtime::component::bindgen!({
        path: "wit",
        world: "app",
        // The host owns the message resource; the guest reads it by handle.
        with: { "wasi:messaging/types@0.2.0-draft.message": super::HostMessage },
        // `handle` runs async host-side so a stuck guest can be cancelled by its epoch deadline.
        exports: { default: async },
    });
}
use bindings::wasi::messaging::types as wit_types;
use bindings::{App, AppPre};

/// One event's message, host-owned. The guest reads it through the wasi:messaging `message` resource.
pub struct HostMessage {
    topic: Option<String>,
    content_type: Option<String>,
    data: Vec<u8>,
    metadata: Vec<(String, String)>,
}

/// Per-store host state: minimal WASI (clocks/random/io, inherited stdio) and the resource table.
struct State {
    wasi: WasiCtx,
    table: ResourceTable,
}

impl State {
    fn new() -> Self {
        // Inherit stdio so the guest's `println!` is observable in runtimed's output.
        let mut builder = WasiCtxBuilder::new();
        builder.inherit_stdout().inherit_stderr();
        State {
            wasi: builder.build(),
            table: ResourceTable::new(),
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

impl wit_types::Host for State {}

impl wit_types::HostMessage for State {
    fn new(&mut self, data: Vec<u8>) -> Resource<HostMessage> {
        self.table
            .push(HostMessage {
                topic: None,
                content_type: None,
                data,
                metadata: Vec::new(),
            })
            .expect("resource table push")
    }
    fn topic(&mut self, this: Resource<HostMessage>) -> Option<String> {
        self.table.get(&this).unwrap().topic.clone()
    }
    fn content_type(&mut self, this: Resource<HostMessage>) -> Option<String> {
        self.table.get(&this).unwrap().content_type.clone()
    }
    fn set_content_type(&mut self, this: Resource<HostMessage>, ct: String) {
        self.table.get_mut(&this).unwrap().content_type = Some(ct);
    }
    fn data(&mut self, this: Resource<HostMessage>) -> Vec<u8> {
        self.table.get(&this).unwrap().data.clone()
    }
    fn set_data(&mut self, this: Resource<HostMessage>, data: Vec<u8>) {
        self.table.get_mut(&this).unwrap().data = data;
    }
    fn metadata(&mut self, this: Resource<HostMessage>) -> Option<Vec<(String, String)>> {
        let m = &self.table.get(&this).unwrap().metadata;
        if m.is_empty() { None } else { Some(m.clone()) }
    }
    fn add_metadata(&mut self, this: Resource<HostMessage>, key: String, value: String) {
        // The WIT contract is overwrite-on-same-key (types.wit), not append.
        let meta = &mut self.table.get_mut(&this).unwrap().metadata;
        meta.retain(|(k, _)| *k != key);
        meta.push((key, value));
    }
    fn set_metadata(&mut self, this: Resource<HostMessage>, meta: Vec<(String, String)>) {
        self.table.get_mut(&this).unwrap().metadata = meta;
    }
    fn remove_metadata(&mut self, this: Resource<HostMessage>, key: String) {
        self.table
            .get_mut(&this)
            .unwrap()
            .metadata
            .retain(|(k, _)| *k != key);
    }
    fn drop(&mut self, this: Resource<HostMessage>) -> wasmtime::Result<()> {
        self.table.delete(this)?;
        Ok(())
    }
}

impl wit_types::HostClient for State {
    fn connect(&mut self, _name: String) -> Result<Resource<wit_types::Client>, wit_types::Error> {
        Err(wit_types::Error::Other(
            "runtimed delivers only; no outbound client".into(),
        ))
    }
    fn disconnect(&mut self, _this: Resource<wit_types::Client>) -> Result<(), wit_types::Error> {
        Ok(())
    }
    fn drop(&mut self, this: Resource<wit_types::Client>) -> wasmtime::Result<()> {
        self.table.delete(this)?;
        Ok(())
    }
}

/// A pre-instantiated component: imports resolved and export indices computed once at load, so
/// rebuilding an instance after a trap is cheap (wasmtime's InstancePre idiom).
pub struct Runtime {
    engine: Engine,
    pre: AppPre<State>,
}

impl Runtime {
    pub fn load(component: &Path) -> Result<Self> {
        // epoch_interruption lets a runaway handle hit a deadline and trap instead of hanging the loop.
        let mut config = Config::new();
        config.epoch_interruption(true);
        let engine = Engine::new(&config)
            .map_err(anyhow::Error::from)
            .context("engine")?;
        let loaded = Component::from_file(&engine, component)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("loading component {}", component.display()))?;
        let mut linker = Linker::<State>::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(anyhow::Error::from)
            .context("link wasi")?;
        App::add_to_linker::<_, HasSelf<_>>(&mut linker, |s| s)
            .map_err(anyhow::Error::from)
            .context("link messaging host")?;
        let pre = AppPre::new(
            linker
                .instantiate_pre(&loaded)
                .map_err(anyhow::Error::from)?,
        )
        .map_err(anyhow::Error::from)
        .context("pre-instantiate")?;
        Ok(Runtime { engine, pre })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub async fn instantiate(&self) -> Result<Instance> {
        let mut store = Store::new(&self.engine, State::new());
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
    /// Move the event in as a message resource and call the guest's `handle`. Borrows the event so a
    /// failed attempt can be retried against a fresh instance.
    pub async fn deliver(&mut self, event: &Event) -> Delivered {
        let msg = self
            .store
            .data_mut()
            .table
            .push(HostMessage {
                topic: Some(event.topic.clone()),
                content_type: event.content_type.clone(),
                data: event.payload.clone(),
                metadata: Vec::new(),
            })
            .expect("resource table push");
        // A stuck handle trips this deadline and traps rather than hanging the host.
        self.store.set_epoch_deadline(HANDLE_TIMEOUT_TICKS);
        match self
            .app
            .wasi_messaging_incoming_handler()
            .call_handle(&mut self.store, msg)
            .await
        {
            Ok(Ok(())) => Delivered::Ok,
            Ok(Err(e)) => Delivered::Failed(anyhow!("handler returned error: {e:?}")),
            Err(trap) => Delivered::Failed(trap.into()),
        }
    }
}
