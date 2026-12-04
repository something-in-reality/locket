//! The runner: the unit `runner`, which runs a host's apps, WebAssembly components of standard
//! WASI worlds, in one wasmtime engine over the unit's [`Client`](client::Client).
//!
//! [`Runner`] is the process's one engine: Cranelift, an epoch advanced every [`EPOCH`] at which a
//! running instance yields, and each app's instances in stores of their own, bounded by the app's
//! memory. Its [`Config`] names each app's component and what the app is granted, and is a file of
//! the host's system; [`Runner::reload`] takes a new one, swapping the apps whose entry changed.
//! [`check`] loads every component of a configuration against its grants without joining the
//! locket, as the host's system build runs it.
//!
//! An app is backed by the runner's client:
//!
//! | An app that | Uses | Is backed by |
//! |---|---|---|
//! | Serves HTTP | exports `wasi:http/service` | Each name of its ingress, on [`ALPN`]: HTTP/1.1 on each bidirectional stream, routed by `Host`, in a new instance per request, `Forwarded` kept from the topology's unit `gateway` alone and else naming the caller |
//! | Keeps state | imports `wasi:keyvalue/{store, atomics, batch}` | The log: bucket `notes` of app `site` is the table of topic `site/notes` |
//! | Reacts to state | exports `wasi:keyvalue/watcher` | Each entry of the buckets it watches, in order, one at a time |
//! | Keeps files | imports `wasi:blobstore` | The log and the blob store: container `photos` of app `site` is the table of topic `site/blobs/photos`, naming each object's content, which the store hosts keep |
//! | Reads settings and secrets | imports `wasi:config/store` | Its `config`, and its secrets, each read from the runner's credential of its name |
//! | Logs | `wasi:cli`'s stdout and stderr | Each line an event with field `app`, at `info` and `warn` |
//! | Calls out | imports `wasi:http/client`, `wasi:sockets` | Linked where its [`Outgoing`] grants them |
//!
//! `wasi:keyvalue` is `0.2.0-draft`, the version `wasmtime serve` implements, so a component the
//! runner runs runs there too.
//!
//! # Buckets
//!
//! - The empty identifier names the bucket `default`, the one `wasmtime serve` opens.
//! - A bucket named with a `/` is another prefix's topic: opened read-only where the app's
//!   [`App::read`] holds it, and refused otherwise.
//! - `set` returns once the log holds the entry, and `get` reads the app's own writes. A value
//!   `increment` keeps is its decimal text, as `wasmtime serve`'s store keeps it.
//! - The entries a watcher writes while it handles an entry are committed with the entry's
//!   position in one batch, so an entry's effects are committed once. The position is the entry
//!   of key `<topic>` in the app's own topic `<app>`, the topic of its prefix's own path, which no
//!   bucket names. A handler that traps, or whose `increment` read a value another writer changed
//!   before the commit, is handed the entry again, as is the entry being handled when the runner
//!   stops: its writes were never committed.
//! - A commit whose answer the log loses is not known to have failed. After a backoff the runner
//!   reads the position again from its fold of `<app>`: an entry whose batch the fold holds is
//!   not handed again, and one whose batch the log stored but the fold has not yet received is
//!   handed again and its writes committed a second time, each `set` and `delete` writing its
//!   value again and each `increment` adding again.
//!
//! # Containers
//!
//! - A container is its table: it exists while it holds an object, and `create-container`
//!   refuses one that does. An object's entry is its content's BLAKE3 hash, its size and the
//!   seconds since the Unix epoch at its writing.
//! - A write adds the content to the runner's blob store and has each store host keep it, under
//!   the container's topic, before the entry names it; a removed object's content is kept until
//!   its entry is gone. Each returns once the log holds the entry.
//! - A value an app writes is at most its memory's size. `get-data`'s range is inclusive.
//! - A watcher's writes to a container are committed as it makes them, not with its position.
//!
//! # Loading
//!
//! A component is refused that imports an interface the runner does not implement
//! ([`Error::Unimplemented`]) or that its options do not grant ([`Error::Ungranted`]), that
//! exports no `wasi:http/handler` while its ingress names a host, or no `wasi:keyvalue/watcher`
//! while it watches a bucket ([`Error::Unexported`]).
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
