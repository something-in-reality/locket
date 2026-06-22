//! runtime — the component runtime: the wasmtime embedding hostd is a thin
//! shell over. The control component is instantiated per control request,
//! its `mesh` import implemented against the live endpoint, its environment
//! carrying the host's name and generation. App components answer their own
//! ALPNs through the same shape — fresh instantiation per request, bytes in,
//! bytes out.

pub mod config;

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
    roster: Arc<mesh::Roster>,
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

    async fn status_of(&mut self, peer: String) -> Result<palm::host::types::Report, String> {
        let Some(addr) = self.roster.addr_of(&peer) else {
            return Err(format!("`{peer}` is not a roster peer"));
        };
        // No per-call bound here: the peer probes its own roster serially, so a
        // self-report legitimately takes several dial timeouts when peers are
        // down — a short bound would drop a healthy member from the fold. The
        // operator's FOLD_TIMEOUT bounds the wait; the read is backstopped by
        // the QUIC idle timeout.
        mesh::status(&self.endpoint, addr)
            .await
            .map(Into::into)
            .map_err(|e| format!("{e:#}"))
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
    roster: Arc<mesh::Roster>,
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
            roster: Arc::new(roster),
        })))
    }

    /// A fresh instance of the control component, its environment carrying
    /// the host's name and generation. The generation is read per request,
    /// so a system switch shows up without restarting the daemon.
    async fn instance(&self) -> Result<(Store<HostState>, Control)> {
        let inner = &self.0;
        let generation = tokio::fs::read_link("/run/current-system")
            .await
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
        Ok((store, control))
    }

    /// This host's own report, through the guest.
    async fn status(&self) -> Result<mesh::StatusReport> {
        let (mut store, control) = self.instance().await?;
        let report = control
            .palm_host_status()
            .call_get(&mut store)
            .await
            .map_err(anyhow::Error::from)
            .context("calling status.get")?;
        Ok(report.into())
    }

    /// The fleet, folded by the guest: it calls back through `status-of` for
    /// every peer, and this host dials each on its behalf — native code only
    /// moves the bytes.
    async fn fleet(&self) -> Result<Vec<mesh::StatusReport>> {
        let (mut store, control) = self.instance().await?;
        let reports = control
            .palm_host_status()
            .call_fleet(&mut store)
            .await
            .map_err(anyhow::Error::from)
            .context("calling status.fleet")?;
        Ok(reports.into_iter().map(Into::into).collect())
    }
}

impl fmt::Debug for ControlHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlHost")
            .field("host", &self.0.host)
            .finish_non_exhaustive()
    }
}

/// The guest's report and the wire's report are the same shape; bindgen owns
/// one, serde the other, and these are the two places they meet — call_get /
/// call_fleet folding inward, status-of folding outward. wRPC retires both.
impl From<palm::host::types::Report> for mesh::StatusReport {
    fn from(report: palm::host::types::Report) -> Self {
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

impl From<mesh::StatusReport> for palm::host::types::Report {
    fn from(report: mesh::StatusReport) -> Self {
        palm::host::types::Report {
            host: report.host,
            generation: report.generation,
            peers: report
                .peers
                .into_iter()
                .map(|p| palm::host::types::PeerReport {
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
            let written = match request {
                mesh::Request::Status => match self.status().await {
                    Ok(report) => mesh::write_response(&mut send, &report).await,
                    Err(e) => {
                        tracing::warn!("control: status failed: {e:#}");
                        continue;
                    }
                },
                mesh::Request::Fleet => match self.fleet().await {
                    Ok(reports) => mesh::write_response(&mut send, &reports).await,
                    Err(e) => {
                        tracing::warn!("control: fleet failed: {e:#}");
                        continue;
                    }
                },
            };
            if let Err(e) = written {
                tracing::warn!("control: response failed: {e:#}");
            }
        }
        Ok(())
    }
}

/// One app frame, either direction. Generous enough for v0 payloads;
/// streaming replaces framing when wRPC lands.
const APP_FRAME_LIMIT: usize = 1024 * 1024;

/// Per-instantiation store state for apps: WASI only. Imports grow per
/// capability, never speculatively — an app asking for the mesh is a WIT
/// change, not a default.
struct AppState {
    wasi: WasiCtx,
    table: ResourceTable,
}

impl WasiView for AppState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// An app's server: accepts the app's ALPN and moves each request's bytes
/// through the component's `handle` export. The component is loaded once;
/// instantiation is per request. The host routes bytes and interprets
/// none of them.
#[derive(Clone)]
pub struct AppHost(Arc<AppInner>);

struct AppInner {
    engine: Engine,
    component: Component,
    linker: Linker<AppState>,
    name: String,
    host: String,
}

impl AppHost {
    pub fn new(component: &Path, name: String, host: String) -> Result<Self> {
        let engine = Engine::default();
        let component = Component::from_file(&engine, component)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("loading app component {}", component.display()))?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(anyhow::Error::from)
            .context("linking wasi")?;
        Ok(AppHost(Arc::new(AppInner {
            engine,
            component,
            linker,
            name,
            host,
        })))
    }

    async fn answer(&self, request: Vec<u8>) -> Result<Vec<u8>> {
        let inner = &self.0;
        let mut builder = WasiCtxBuilder::new();
        builder.env("PALM_HOST", &inner.host);
        let mut store = Store::new(
            &inner.engine,
            AppState {
                wasi: builder.build(),
                table: ResourceTable::new(),
            },
        );
        let instance = inner
            .linker
            .instantiate_async(&mut store, &inner.component)
            .await
            .map_err(anyhow::Error::from)
            .with_context(|| format!("instantiating app `{}`", inner.name))?;
        let handle = instance
            .get_typed_func::<(Vec<u8>,), (Vec<u8>,)>(&mut store, "handle")
            .map_err(anyhow::Error::from)
            .with_context(|| {
                format!(
                    "app `{}` exports no `handle: func(list<u8>) -> list<u8>`",
                    inner.name
                )
            })?;
        let (response,) = handle
            .call_async(&mut store, (request,))
            .await
            .map_err(anyhow::Error::from)
            .with_context(|| format!("calling app `{}`", inner.name))?;
        Ok(response)
    }
}

impl fmt::Debug for AppHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppHost")
            .field("name", &self.0.name)
            .finish_non_exhaustive()
    }
}

impl ProtocolHandler for AppHost {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        while let Ok((mut send, mut recv)) = connection.accept_bi().await {
            let request = match recv.read_to_end(APP_FRAME_LIMIT).await {
                Ok(request) => request,
                Err(e) => {
                    tracing::warn!(app = %self.0.name, "unreadable request: {e:#}");
                    continue;
                }
            };
            match self.answer(request).await {
                Ok(response) => {
                    if let Err(e) = send
                        .write_all(&response)
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|()| send.finish().map_err(anyhow::Error::from))
                    {
                        tracing::warn!(app = %self.0.name, "response failed: {e:#}");
                    }
                }
                Err(e) => tracing::warn!(app = %self.0.name, "answering failed: {e:#}"),
            }
        }
        Ok(())
    }
}
