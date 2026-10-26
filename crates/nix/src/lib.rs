//! nix: the boundary to the nix command.
//!
//! Each operation runs `nix` from a typed value, returns a typed value, and follows nix's
//! structured log onto `tracing`: every activity is a span under its parent, and every result and
//! message an event.
//!
//! - [`Tree::add`] puts a directory into the store, pinned by its NAR hash.
//! - [`Expression::evaluate`] evaluates an attribute of an expression to the [`Derivation`] it
//!   names, typed by its [`Output`], with the store path its output builds.
//! - [`Derivation::build`] realises that output, linked so the garbage collector keeps it, and
//!   returns it as its `Output`: a NixOS [`System`], or a type of the caller's.
//! - [`StorePath::closure`] returns every store path a path refers to.
//! - [`FlakeRef::prefetch`] fetches a reference into the store.
//!
//! # Examples
//!
//! Build a derivation only when its output differs from the one deployed:
//!
//! ```no_run
//! use std::path::Path;
//!
//! use nix::{Expression, Output, StorePath};
//!
//! /// A built `hello`.
//! struct Hello(StorePath);
//!
//! impl Output for Hello {
//!     type Error = nix::Error;
//!
//!     fn from_out_path(out_path: StorePath) -> nix::Result<Self> {
//!         Ok(Hello(out_path))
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
//!     derivation.build(Path::new("result")).await?;
//! }
//! # Ok(())
//! # }
//! ```

mod command;
mod derivation;
mod digest;
mod error;
mod expression;
mod flake_ref;
mod log;
mod nar_hash;
mod platform;
mod prefetched;
mod store_path;
mod system;
mod tree;

pub use derivation::{Derivation, Output};
pub use digest::Digest;
pub use error::{Error, Result};
pub use expression::Expression;
pub use flake_ref::FlakeRef;
pub use nar_hash::NarHash;
pub use platform::Platform;
pub use prefetched::{Locked, Prefetched};
pub use store_path::StorePath;
pub use system::System;
pub use tree::Tree;
