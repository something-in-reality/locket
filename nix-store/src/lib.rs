//! What the nix components share: nix run through `locket:proc`, a store path moved between hosts
//! as nix's own export format, and a host switched to the declaration.
//!
//! - [`proc`]: a program of the host run through `locket:proc`, its standard error read as it
//!   runs, and nix's command line.
//! - [`store`]: the host's store through `nix-store`, as `locket:nix/store` reads and adds it,
//!   what a host fetches through another's, and the links that root what a component keeps.
//! - [`file`]: a file of a directory the component's grant names.
//! - [`log`]: nix's standard error under `--log-format internal-json`: what a build reports, and
//!   what a failure reports.
//! - [`reconcile`]: a round of a component's work run again, with a backoff, until it is done.
//! - [`system`]: what switching a host to the declaration shares.
//!
//! # Examples
//!
//! Fetch a host's system, first from nix's substituters and then from its builder:
//!
//! ```no_run
//! use locket::schema::nix::StorePath;
//!
//! # async fn fetched(system: StorePath) -> nix_store::Result<()> {
//! nix_store::store::fetch(&[system]).await?;
//! # Ok(())
//! # }
//! ```

mod error;
pub mod file;
pub mod log;
pub mod proc;
pub mod reconcile;
pub mod store;
pub mod system;

pub use error::{Error, Result};
