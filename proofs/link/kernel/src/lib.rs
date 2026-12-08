//! The link on wasmtime 51: a package's import is linked to the component that exports it from
//! the two components' types alone, with no code generated for the package.
//!
//! [`link()`] defines each function a component imports as a host function that writes the
//! request's values as postcard ([`codec`]) and hands them, with a [`Pipe`] for each
//! `stream<u8>`, to a [`Target`]. An [`Instance`]'s export is a target on its own host; a
//! [`wire::Wire`] carries a request to the export on another.

pub mod codec;
pub mod instance;
pub mod link;
mod pipe;
pub mod wire;

pub use instance::Instance;
pub use link::{Error, Message, Pipe, Target, link};

use std::fmt;

use wasmtime::component::{Linker, ResourceTable};
use wasmtime::{Config, Engine, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

/// What a component's store holds: WASI's context, its resources, and the bound on its memory.
pub struct State {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State").finish_non_exhaustive()
    }
}

impl State {
    /// Returns the state of a component whose linear memory grows to `memory` bytes at most, and
    /// whose standard error is this process's.
    pub fn new(memory: usize) -> State {
        State {
            wasi: WasiCtx::builder().inherit_stderr().build(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new().memory_size(memory).build(),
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

/// Returns the engine: components with the async ABI.
///
/// # Errors
///
/// Returns an error where the host cannot compile WebAssembly.
pub fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    Engine::new(&config)
}

/// Returns a linker of WASI 0.3, to which [`link()`] adds a component's imports.
///
/// # Errors
///
/// Returns an error where WASI's definitions conflict, which they do not.
pub fn linker(engine: &Engine) -> wasmtime::Result<Linker<State>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    Ok(linker)
}
