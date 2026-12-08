//! nix's store, as locket's components reach it: the daemon's worker protocol, NARs, exports and
//! closures, and store paths carried through `blob`.
//!
//! Everything but [`proc`] is generic over the streams it reads and writes, and does no I/O of
//! its own. [`Daemon`] speaks the worker protocol over any reader and writer of the daemon's
//! streams; [`proc::daemon`] runs `nix-daemon --stdio` through `locket:proc` and hands it the
//! program's standard output and input. [`blob`] carries store paths between the daemon and
//! `blob` through any [`locket::Client`].
//!
//! - [`Daemon`]: which paths the store holds, what it records of one, a path added from its NAR,
//!   a path's NAR read, a derivation realised and its outputs.
//! - [`nar`]: a NAR read as it streams.
//! - [`export`]: the stream `nix-store --export` writes, read as it streams.
//! - [`closure`]: a closure, each path after the paths it refers to.
//! - [`blob`]: an export or a built closure added to the store from `blob`, and a closure or a
//!   file added to `blob` from the store.
//! - [`proc`]: the daemon and other programs of the host, through `locket:proc`.
//! - [`reconcile`]: the loop of rounds the components run, and the wait between them.
//!
//! # Examples
//!
//! Install the closure of a built system:
//!
//! ```no_run
//! use locket::{Blob, Client};
//!
//! # async fn install(client: &impl Client, closure: Blob) -> nix_store::Result<()> {
//! let mut daemon = nix_store::proc::daemon().await?;
//! nix_store::blob::install(client, &mut daemon, &closure).await?;
//! # Ok(())
//! # }
//! ```

pub mod blob;
pub mod closure;
mod daemon;
mod error;
pub mod export;
pub mod nar;
mod path_info;
pub mod proc;
pub mod reconcile;
mod wire;

pub use daemon::{Daemon, Nar};
pub use error::{Error, Result};
pub use path_info::PathInfo;
