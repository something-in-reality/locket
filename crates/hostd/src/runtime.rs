//! The component runtime: palm.wasm instantiated per control request, its
//! `mesh` import implemented against the live endpoint, its environment
//! carrying the host's name and generation.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Engine, Store};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

wasmtime::component::bindgen!({
    path: "../../wit",
    world: "control",
    imports: { default: async },
    exports: { default: async },
});

/// Per-instantiation store state: WASI plus the host side of the `mesh`
/// import.
struct HostState {
    wasi: WasiCtx,
    table: ResourceTable,
    endpoint: mesh::Endpoint,
    roster: mesh::Roster,
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl palm::host::mesh::Host for HostState {
    async fn peers(&mut self) -> Vec<String> {
        self.roster.peers.iter().map(|p| p.name.clone()).collect()
    }

    async fn probe(&mut self, peer: String) -> bool {
        mesh::probe(&self.endpoint, &self.roster, &peer).await
    }
}

/// The control protocol's server: accepts mesh connections and routes each
/// request into the control component. The component is loaded once;
/// instantiation is per request, so every answer runs in a fresh store.
#[derive(Clone)]
pub struct ControlHost(Arc<Inner>);

struct Inner {
    engine: Engine,
    component: Component,
    linker: Linker<HostState>,
    host: String,
    endpoint: mesh::Endpoint,
    roster: mesh::Roster,
}

impl ControlHost {
    pub fn new(
        component: &Path,
        host: String,
        endpoint: mesh::Endpoint,
        roster: mesh::Roster,
    ) -> Result<Self> {
        let engine = Engine::default();
        let component = Component::from_file(&engine, component)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("loading component {}", component.display()))?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(anyhow::Error::from)
            .context("linking wasi")?;
        palm::host::mesh::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(anyhow::Error::from)
            .context("linking mesh")?;
        Ok(ControlHost(Arc::new(Inner {
            engine,
            component,
            linker,
            host,
            endpoint,
            roster,
        })))
    }

    async fn answer(&self, request: mesh::Request) -> Result<mesh::StatusReport> {
        match request {
            mesh::Request::Status => self.status().await,
        }
    }

    async fn status(&self) -> Result<mesh::StatusReport> {
        let inner = &self.0;
        // The generation is read per request, so a system switch shows up
        // without restarting the daemon.
        let generation = std::fs::read_link("/run/current-system")
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let mut builder = WasiCtxBuilder::new();
        builder
            .env("PALM_HOST", &inner.host)
            .env("PALM_GENERATION", &generation);
        let mut store = Store::new(
            &inner.engine,
            HostState {
                wasi: builder.build(),
                table: ResourceTable::new(),
                endpoint: inner.endpoint.clone(),
                roster: inner.roster.clone(),
            },
        );
        let control = Control::instantiate_async(&mut store, &inner.component, &inner.linker)
            .await
            .map_err(anyhow::Error::from)
            .context("instantiating control component")?;
        let report = control
            .palm_host_status()
            .call_get(&mut store)
            .await
            .map_err(anyhow::Error::from)
            .context("calling status.get")?;
        Ok(report.into())
    }
}

impl fmt::Debug for ControlHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlHost")
            .field("host", &self.0.host)
            .finish_non_exhaustive()
    }
}

/// The guest's report and the wire's report are the same shape twice —
/// bindgen owns one, serde the other; this is the single place they meet.
/// wRPC retires the wire struct and this impl with it.
impl From<exports::palm::host::status::Report> for mesh::StatusReport {
    fn from(report: exports::palm::host::status::Report) -> Self {
        mesh::StatusReport {
            host: report.host,
            generation: report.generation,
            peers: report
                .peers
                .into_iter()
                .map(|p| mesh::PeerStatus {
                    name: p.name,
                    reachable: p.reachable,
                })
                .collect(),
        }
    }
}

impl ProtocolHandler for ControlHost {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // Streams arrive until the peer closes the connection; probe
        // connections carry none at all.
        while let Ok((mut send, mut recv)) = connection.accept_bi().await {
            let request = match mesh::read_request(&mut recv).await {
                Ok(request) => request,
                Err(e) => {
                    tracing::warn!("control: unreadable request: {e:#}");
                    continue;
                }
            };
            match self.answer(request).await {
                Ok(report) => {
                    if let Err(e) = mesh::write_response(&mut send, &report).await {
                        tracing::warn!("control: response failed: {e:#}");
                    }
                }
                Err(e) => tracing::warn!("control: answering failed: {e:#}"),
            }
        }
        Ok(())
    }
}
