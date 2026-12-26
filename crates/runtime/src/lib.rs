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
//! Running an app under the configuration at a position of the log:
//!
//! ```
//! use locket_core::{App, AppName, Log, Position};
//! use locket_runtime::{Outside, Result, Runtime};
//!
//! async fn run(
//!     runtime: &Runtime<impl Log + 'static, impl Log + 'static, impl Outside>,
//!     name: AppName,
//!     app: &App,
//!     configuration: Position,
//! ) -> Result<()> {
//!     let app = runtime.load(name, app).await?;
//!     app.run(configuration).await;
//!     Ok(())
//! }
//! ```

mod app;
mod call;
mod requests;
mod shape;
mod world;

pub use app::{App, Runtime};
pub use requests::Outside;
pub use shape::Shape;
pub use wasmtime::{Error, Result};
pub use world::{LinkError, Parameter, World, link};
