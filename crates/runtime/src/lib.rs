//! Runs the apps of a locket.
//!
//! An app is a WebAssembly component. Its [`World`] lists what it needs and which event types it
//! handles, reads and publishes, and [`link`] finds a source for each of these. A [`Runtime`] loads
//! the apps of a host. An [`App`] handles the events of a [`Log`](locket_core::Log), answers web
//! requests, and has its requests to accounts performed. Everything outside of the log is given in
//! as an [`Outside`], so a simulation runs the same code.
//!
//! # Examples
//!
//! Running an app of a configuration, which is an event of the log:
//!
//! ```
//! use std::sync::Arc;
//!
//! use locket_core::{App, AppName, Event, Log};
//! use locket_runtime::{Outside, Result, Runtime};
//!
//! async fn run(
//!     runtime: &Arc<Runtime<impl Log + 'static, impl Outside>>,
//!     name: AppName,
//!     app: &App,
//!     configuration: &Event,
//! ) -> Result<()> {
//!     let app = runtime.load(name, app, configuration).await?;
//!     app.run().await;
//!     Ok(())
//! }
//! ```

mod app;
mod blob;
mod call;
mod effects;
mod operations;
mod shape;
mod world;

pub use app::{App, Runtime, begin};
pub use effects::{Body, KEPT, Outside};
pub use shape::Shape;
pub use wasmtime::{Error, Result};
pub use world::{EventType, Parameter, World, link};
