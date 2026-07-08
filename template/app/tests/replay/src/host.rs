//! The wasmtime seat: load the built component, deliver one event into its wasi:messaging
//! `incoming-handler`, capture what it wrote. The delivery contract mirrors runtimed's host —
//! minus the broker, the daemon, and the clock: synchronous, because fixture-replay needs
//! determinism, not cancellation.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use wasmtime::component::{Component, HasSelf, Linker, Resource, ResourceTable};
use wasmtime::{Engine, Store};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::Event;

mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit",
        world: "app",
        // The host owns the message resource; the guest reads it by handle.
        with: { "wasi:messaging/types@0.2.0-draft.message": super::HostMessage },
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

/// Per-store host state: minimal WASI with stdout captured into the transcript's pipe.
struct State {
    wasi: WasiCtx,
    table: ResourceTable,
}

impl State {
    fn new(stdout: MemoryOutputPipe) -> Self {
        let mut builder = WasiCtxBuilder::new();
        builder.stdout(stdout).inherit_stderr();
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
            "the replay harness delivers only; no outbound client".into(),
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

/// The loaded component plus the one stdout pipe every instance writes into, so the transcript
/// survives an instance rebuild.
pub struct Harness {
    engine: Engine,
    pre: AppPre<State>,
    stdout: MemoryOutputPipe,
}

impl Harness {
    pub fn load(component: &Path) -> Result<Self> {
        let engine = Engine::default();
        let loaded = Component::from_file(&engine, component)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("loading component {}", component.display()))?;
        let mut linker = Linker::<State>::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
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
        Ok(Harness {
            engine,
            pre,
            stdout: MemoryOutputPipe::new(1 << 20),
        })
    }

    pub fn instantiate(&self) -> Result<Instance> {
        let mut store = Store::new(&self.engine, State::new(self.stdout.clone()));
        let app = self
            .pre
            .instantiate(&mut store)
            .map_err(anyhow::Error::from)
            .context("instantiate component")?;
        Ok(Instance { store, app })
    }

    /// Everything the guest has written to stdout so far; the caller slices per delivery.
    pub fn stdout(&self) -> Vec<u8> {
        self.stdout.contents().to_vec()
    }
}

/// The outcome of one delivery — under runtimed, `Ok` is what commits the offset.
pub enum Outcome {
    Ok,
    Failed(String),
}

/// A live instance. Reused across events like runtimed's resident instance; the caller rebuilds
/// it after a `Failed` so a trap cannot poison the next event.
pub struct Instance {
    store: Store<State>,
    app: App,
}

impl Instance {
    pub fn deliver(&mut self, event: &Event) -> Outcome {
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
        match self
            .app
            .wasi_messaging_incoming_handler()
            .call_handle(&mut self.store, msg)
        {
            Ok(Ok(())) => Outcome::Ok,
            Ok(Err(e)) => Outcome::Failed(format!("handler: {e:?}")),
            // First line only: a trap's backtrace is not part of the contract.
            Err(trap) => Outcome::Failed(
                anyhow!(trap)
                    .to_string()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            ),
        }
    }
}
