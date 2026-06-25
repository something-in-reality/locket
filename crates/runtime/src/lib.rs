//! runtime — the wasmtime engine palmd embeds. Running components is the point,
//! so the engine lives here. How a component is invoked is decided when the
//! first one has a (log-driven) reason to run: no transport lives here, and no
//! host-to-host request channel — interaction is the log's. Checkpoint 1 keeps
//! the engine ready and nothing more.

pub mod config;

use wasmtime::Engine;

/// palmd's wasmtime engine. The component runtime builds on this; the invoke
/// path arrives with the first component that has a reason to run.
pub fn engine() -> Engine {
    Engine::default()
}
