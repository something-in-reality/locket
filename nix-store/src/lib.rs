//! What the nix components share: nix run through `locket:proc` against the host's binary cache.
//!
//! - [`proc`]: a program of the host run through `locket:proc`, its standard error read as it
//!   runs, and nix's command line.
//! - [`file`]: a file of a directory the component's grant names.
//! - [`log`]: nix's standard error under `--log-format internal-json`: what a build reports, and
//!   what a failure reports.
//! - [`cache`]: the cache `nix-cache` serves on a host, and the arguments under which nix
//!   publishes to it and substitutes from it.
//! - [`narinfo`]: a narinfo as nix writes it.
//! - [`reconcile`]: a round of a component's work run again, with a backoff, until it is done.
//! - [`system`]: a host's system, and what switching a host to the declared one shares.
//!
//! # Examples
//!
//! Publish a store path and its closure to the host's cache:
//!
//! ```no_run
//! use locket::schema::nix::StorePath;
//! use nix_store::{Cache, proc};
//!
//! # async fn publish(path: StorePath) -> nix_store::Result<()> {
//! let cache: Cache = "5000".parse()?;
//! proc::output(proc::nix(cache.publish([&path]))).await?;
//! # Ok(())
//! # }
//! ```

pub mod cache;
mod error;
pub mod file;
pub mod log;
pub mod narinfo;
pub mod proc;
pub mod reconcile;
pub mod system;

pub use cache::Cache;
pub use error::{Error, Result};
pub use narinfo::Narinfo;
