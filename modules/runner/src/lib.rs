//! The runner: the unit `runner`, which runs a host's apps, WebAssembly components of standard
//! WASI worlds, in one wasmtime engine over the unit's [`Client`](client::Client).
//!
//! [`Runner`] is the process's one engine: Cranelift, an epoch advanced every [`EPOCH`] at which a
//! running instance yields, and each app's instances in stores of their own, bounded by the app's
//! memory. Its [`Config`], a file of the host's system, names each app's component and what the
//! app is granted; [`Runner::reload`] takes a new one, swapping the apps whose entry changed.
//! [`check`] loads every component of a configuration against its grants without joining the
//! locket, as the host's system build runs it.
//!
//! | An app that | Uses | Is backed by |
//! |---|---|---|
//! | Serves HTTP | exports `wasi:http/handler` | Each name of its ingress, on [`ALPN`]: HTTP/1.1 on each bidirectional stream, routed by `Host`, in a new instance per request |
//! | Keeps state | imports `wasi:keyvalue/{store, atomics, batch}` | The log: bucket `notes` of app `site` is the table of topic `site/notes` |
//! | Reacts to state | exports `wasi:keyvalue/watcher` | Each entry of the buckets it watches, in order, one at a time |
//! | Keeps files | imports `wasi:blobstore` | The log and the blob store: container `photos` of app `site` is the table of topic `site/blobs/photos`, naming each object's content, which the store hosts keep |
//! | Reads settings and secrets | imports `wasi:config/store` | Its `config`, and its secrets, each read from the runner's credential of its name |
//! | Logs | `wasi:cli`'s stdout and stderr | Each line an event with field `app`, at `info` and `warn` |
//! | Calls out | imports `wasi:http/client`, `wasi:sockets` | Linked where its [`Outgoing`] grants them |
//!
//! `wasi:keyvalue` is `0.2.0-draft`, the version `wasmtime serve` implements, so an app the
//! runner runs runs there too.
//!
//! `engine` loads a component against its grants, `http` serves the apps' ingress, `keyvalue` and
//! `watcher` the buckets, `blobstore` the containers, and `runner` the apps of a configuration.
//!
//! # Examples
//!
//! ```no_run
//! use client::Client;
//! use runner::{Config, Runner};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let config = Config::read("/etc/locket/runner.toml")?;
//! runner::check(&config)?;
//! let runner = Runner::connect(Client::from_systemd()?, config).await?;
//! runner.reload(Config::read("/etc/locket/runner.toml")?).await?;
//! # Ok(())
//! # }
//! ```

mod blobstore;
mod config;
mod engine;
mod error;
mod http;
mod keyvalue;
mod runner;
mod state;
mod stdio;
mod watcher;

use std::time::Duration;

pub use config::{App, Config, Outgoing};
pub use engine::check;
pub use error::{Error, Result};
pub use runner::Runner;

/// The ALPN the runner serves its apps' HTTP on: HTTP/1.1 on each bidirectional stream.
pub const ALPN: client::net::Alpn = client::net::Alpn::from_static("locket/http/1");

/// The largest linear memory of an app's instance, in bytes, unless its [`App::memory`] sets
/// another.
pub const MEMORY: usize = 64 * 1024 * 1024;

/// The most bytes of a request's body an app is handed; past them, reading the body fails with
/// `wasi:http`'s `HTTP-request-body-size`.
pub const BODY: usize = 16 * 1024 * 1024;

/// The interval at which a running instance yields to the host.
pub const EPOCH: Duration = Duration::from_millis(10);

/// The time an app has to send a response's headers.
const RESPONSE: Duration = Duration::from_secs(30);

/// The time a watcher has to handle an entry.
const HANDLE: Duration = Duration::from_mins(10);
