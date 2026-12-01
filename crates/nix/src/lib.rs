//! nix: the boundary to nix, its daemon for the store and its command for evaluation.
//!
//! [`Daemon`] speaks nix's worker protocol to the daemon that holds the store, and every store
//! operation goes through it. Evaluation and the locking of a flake run the `nix` command,
//! and a profile is set with `nix-env`. This crate spawns or builds every command of nix's that
//! belmont runs. The daemon and the `nix` command follow nix's structured log onto `tracing`: every
//! activity is a span under its parent, and every result and message an event.
//!
//! - [`Expression::evaluate`] evaluates an attribute of an expression to the [`Derivation`] it
//!   names, typed by its [`Output`], with the store path its output builds, and
//!   [`Expression::value`] an attribute of an expression over files outside the store to its
//!   value.
//! - [`Derivation::build`] realises that output in any store that holds the derivation's
//!   closure, linked so the garbage collector keeps it, and returns it as its `Output`: a host's
//!   [`System`], or a type of the caller's; [`Derivation::built`] says whether a store holds that
//!   output already.
//! - [`Tree::add`] adds a [`FileSystemObject`] to the store, pinned by its NAR hash.
//! - [`StorePath::closure`] returns the [`PathInfo`] of every store path a path refers to, each
//!   after the paths it refers to.
//! - [`Daemon::nar_from_path`] and [`Daemon::add_to_store_nar`] carry a path between stores as its
//!   NAR.
//! - [`FlakeRef::lock`] has nix lock a flake's inputs into its `flake.lock`, and
//!   [`FlakeRef::update`] lock them again, as `nix flake lock` and `nix flake update` do;
//!   [`LockFile::inputs`] reads from `flake.lock` the inputs each input declares.
//! - [`Profile::set`] sets a profile to a store path with `nix-env`, and
//!   [`Profile::set_command`] returns that command for a caller that runs it with another user's
//!   privileges. [`Profile::SYSTEM`], [`System::CURRENT`] and [`System::BOOTED`] are the system's
//!   profile and links.
//! - [`Daemon::set_options`] sets the settings of a connection's operations, as `--builders`
//!   names the machines a build may run on, and [`Config::show`] reads the platforms nix on this
//!   machine builds for.
//!
//! # Examples
//!
//! Build a derivation only when its output differs from the one deployed:
//!
//! ```no_run
//! use std::path::Path;
//!
//! use nix::{Daemon, Derivation, Expression, Output, StorePath};
//!
//! /// A built `hello`.
//! struct Hello(StorePath);
//!
//! impl Output for Hello {
//!     type Error = nix::Error;
//!
//!     fn from_derivation(derivation: &Derivation<Self>) -> nix::Result<Self> {
//!         Ok(Hello(derivation.out_path().clone()))
//!     }
//! }
//!
//! # async fn deploy(deployed: Option<StorePath>) -> nix::Result<()> {
//! let derivation = Expression::new(
//!     r#"{ name }: { hello = derivation { inherit name; system = "aarch64-linux"; builder = "/bin/sh"; }; }"#,
//! )
//! .argstr("name", "hello")
//! .evaluate::<Hello>("hello")
//! .await?;
//! if deployed.as_ref() != Some(derivation.out_path()) {
//!     let mut daemon = Daemon::connect().await?;
//!     derivation.build(&mut daemon, Path::new("result")).await?;
//! }
//! # Ok(())
//! # }
//! ```

mod command;
mod config;
mod daemon;
mod derivation;
mod digest;
mod error;
mod expression;
mod file_system_object;
mod flake_ref;
mod lock_file;
mod log;
mod nar_hash;
mod path_info;
mod platform;
mod profile;
mod store_path;
mod system;
#[cfg(feature = "test-utils")]
pub mod test_utils;
mod tree;
mod wire;

pub use config::Config;
pub use daemon::Daemon;
pub use derivation::{Derivation, Output};
pub use error::{Error, Result};
pub use expression::Expression;
pub use file_system_object::FileSystemObject;
pub use flake_ref::FlakeRef;
pub use lock_file::LockFile;
pub use nar_hash::NarHash;
pub use path_info::PathInfo;
pub use platform::Platform;
pub use profile::Profile;
pub use store_path::{Short, StorePath};
pub use system::System;
pub use tree::Tree;
