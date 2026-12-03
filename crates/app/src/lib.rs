//! The runtime a host runs apps in: WebAssembly components serving WASI 0.3's `wasi:http/service`
//! world, in wasmtime.
//!
//! [`Apps`] is one engine per process: Cranelift, the pooling allocator bounding each instance's
//! memory at [`MEMORY`], and a thread that advances the engine's epoch every [`EPOCH`], at which a
//! running instance yields. [`Apps::load`] compiles a component into an [`App`], linked against
//! WASI's clocks, random, cli and http and nothing else: stdin is at its end, the environment and
//! arguments are empty, stdout and stderr are lines to `tracing` with field `app`, and an outgoing
//! request is denied. [`App::handle`] answers one request in a fresh instance, as
//! wasmtime-wasi-http's [`ProxyHandler`](wasmtime_wasi_http::handler::ProxyHandler) serves it,
//! within the bounds [`RESPONSE`], [`IDLE`] and [`BODY`]; the app holds only its logic.
//!
//! An app is also handed the log's records, through the `locket:app` world (`handler`): one record
//! to an instance, which reads its state and the locket's blobs as streams and answers with the
//! entries its host appends to the app's own topics. `locket new app <NAME>` writes an app's
//! repository, the world's `wit/app.wit` in it. An app's logic is plain functions its own
//! `cargo test` tests, and its repository depends on nothing of locket.

mod body;
mod error;
mod handler;
mod runtime;
mod stdio;
mod world;

use std::time::Duration;

pub use error::{Error, Result};
pub use handler::{Context, Handled, Output, State};
pub use protocol::app::Entry;
pub use runtime::{App, Apps, Body, Caller};
pub use world::World;

/// The time an app has to send its response's headers.
pub const RESPONSE: Duration = Duration::from_secs(30);

/// The longest wait for the next frame of a request's or a response's body.
pub const IDLE: Duration = Duration::from_secs(60);

/// The largest request body an app is handed, in bytes.
pub const BODY: u64 = 16 * 1024 * 1024;

/// The time an app has to handle a record.
pub const HANDLE: Duration = Duration::from_mins(10);

/// The largest linear memory of an instance, in bytes, unless [`Apps::with_memory`] sets
/// another.
pub const MEMORY: usize = 64 * 1024 * 1024;

/// The requests an instance answers before it is dropped: one, so no request sees another's state
/// and a request that times out ends only its own instance.
pub const REQUESTS_PER_INSTANCE: usize = 1;

/// The interval at which a running instance yields to the host.
pub const EPOCH: Duration = Duration::from_millis(10);
