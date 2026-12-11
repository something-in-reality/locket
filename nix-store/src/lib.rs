//! What the nix components share: nix's command line and log, a store path moved between hosts
//! as nix's own export format, and a host switched to the declaration.
//!
//! - [`store`]: the host's store through `nix-store`, as `locket:nix/store` reads and adds it,
//!   what a host fetches through another's, and the links that root what a component keeps.
//! - [`log`]: nix's command line, and its standard error under `--log-format internal-json`: what
//!   a build reports, and what a failure reports.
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
pub mod log;
pub mod store;
pub mod system;

pub use error::{Error, Result};
