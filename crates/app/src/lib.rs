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
//! An app is also a function of the log's records: handed a record of one of its inputs, one per
//! instance, it reads the locket's blobs as streams and appends records to its own topics
//! (`topic`). `locket new app <NAME>` writes an app's repository, its WIT in `wit/`. An app's
//! logic is plain functions its own `cargo test` tests, and its repository depends on nothing of
//! locket.
//!
//! # Records
//!
//! An app's topics are interfaces of its package `<app>:topics`, each holding the WIT type of its
//! values and `handle: async func(key: list<u8>, value: option<T>, blobs: list<blob>) ->
//! result<_, refusal>`, the shape `wasi:http/handler` has for requests. Every app is linked
//! against the world `locket:app/app`, whose one copy is `template/wit/deps/locket-app/app.wit`:
//! this crate binds it and `locket new app` writes it.
//!
//! | The app | Through |
//! |---|---|
//! | Is handed a record of a topic it exports, one per instance | [`App::handle_record`], each input of [`App::inputs`] |
//! | Appends a record to a topic of its own it imports | the topic's `handle`; [`Output`] |
//! | Reads and adds blobs as streams, so a blob of any size passes through bounded memory | `blobs.read`, `blobs.add` |
//! | Answers done, retry or reject | [`Handled`]; a record it appends names only blobs the call named or added |
//!
//! A value crosses into and out of an instance as its WIT type, which the component model's
//! canonical ABI checks; the host writes it as its WAVE text and parses that as the type the
//! handing app takes ([`Error::Invalid`]). `daemon` runs the handler on a host and keeps the blobs
//! the apps' topics name.
//!
//! # Testing
//!
//! An app's bindings are a shim over its plain functions, which its `cargo test` tests on the
//! native target. Locket's flake builds the template's component, its tests passing, and this
//! crate's in-process tests load it from `LOCKET_TEMPLATE_COMPONENT`, through
//! `test_utils::COMPONENT`.

mod body;
mod error;
mod handler;
mod runtime;
mod stdio;
#[cfg(feature = "test-utils")]
pub mod test_utils;
mod topic;

use std::time::Duration;

pub use error::{Error, Result};
pub use handler::{Context, Handled, Output};
pub use protocol::app::Entry;
pub use runtime::{App, Apps, Body, Caller};

/// The time an app has to send its response's headers.
pub(crate) const RESPONSE: Duration = Duration::from_secs(30);

/// The longest wait for the next frame of a request's or a response's body.
pub(crate) const IDLE: Duration = Duration::from_secs(60);

/// The largest request body an app is handed, in bytes.
pub(crate) const BODY: u64 = 16 * 1024 * 1024;

/// The time an app has to handle a record.
pub(crate) const HANDLE: Duration = Duration::from_mins(10);

/// The largest linear memory of an instance, in bytes, unless [`Apps::with_memory`] sets
/// another.
pub const MEMORY: usize = 64 * 1024 * 1024;

/// The requests an instance answers before it is dropped: one, so no request sees another's state
/// and a request that times out ends only its own instance.
pub(crate) const REQUESTS_PER_INSTANCE: usize = 1;

/// The interval at which a running instance yields to the host.
pub(crate) const EPOCH: Duration = Duration::from_millis(10);
