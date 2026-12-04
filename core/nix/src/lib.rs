//! The boundary to nix: its daemon for the store, its command for evaluation.
//!
//! [`Daemon`] speaks nix's worker protocol; every store operation goes through it. Evaluation and
//! flake locking run `nix`, and a profile is set with `nix-env`. This crate runs every nix command
//! locket runs, and follows nix's structured log onto `tracing`: each activity a span under its
//! parent, each result and message an event.
//!
//! - [`Expression::evaluate`] evaluates an attribute to the [`Derivation`] it names, typed by its
//!   [`Output`]; [`Expression::value`] evaluates an attribute over files outside the store.
//! - [`Derivation::build`] realises the output in a store that holds the derivation's closure,
//!   rooted against garbage collection; [`Derivation::built`] says whether a store holds it.
//! - [`Tree::add`] adds a [`FileSystemObject`] to the store, pinned by its NAR hash.
//! - [`StorePath::closure`] returns the [`PathInfo`] of a path's closure, each after its
//!   references.
//! - [`Daemon::nar_from_path`] and [`Daemon::add_to_store_nar`] carry a path between stores as a
//!   NAR.
//! - [`FlakeRef::lock`] and [`FlakeRef::update`] lock a flake's inputs as `nix flake lock` and
//!   `nix flake update` do; [`LockFile::inputs`] reads each input's inputs from `flake.lock`.
//! - [`Profile::set`] sets a profile with `nix-env`; [`Profile::set_command`] returns that command
//!   for a caller to run with another user's privileges.
//! - [`Config::show`] reads the platforms this machine's nix builds for, locally and on its
//!   `builders`, and its `max-jobs`.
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
//!     let mut daemon = Daemon::connect(Daemon::SOCKET).await?;
//!     derivation.build(&mut daemon, Path::new("result"), |_| {}).await?;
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
#[cfg(any(test, feature = "test-utils"))]
pub mod test_utils;
mod tree;
mod wire;

pub use config::Config;
pub use daemon::Daemon;
pub use derivation::{Derivation, Output};
pub use error::{Error, Result};
pub use expression::{Expression, installable};
pub use file_system_object::FileSystemObject;
pub use flake_ref::FlakeRef;
pub use lock_file::LockFile;
pub use log::{Building, Builds};
pub use nar_hash::NarHash;
pub use path_info::{ContentAddress, PathInfo};
pub use platform::Platform;
pub use profile::Profile;
pub use store_path::{Short, StorePath};
pub use system::System;
pub use tree::Tree;
