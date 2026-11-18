//! lock: the one reader of a cluster's declaration.
//!
//! A cluster is `clusters/<name>/cluster.toml`, the [`Manifest`] its owner writes, and
//! `clusters/<name>/cluster.lock`, its resolutions: a [`Pin`] for each flake
//! reference it names, the ids of the cluster and its hosts, and the id of the log's host.
//!
//! Everything runs under the root seed. [`Secret::write`] seals a plaintext under the root at its
//! source. [`Manifest::lock`] resolves each pin `cluster.lock` lacks or the caller names, derives
//! every id, writes `cluster.lock` when it changed, and returns the [`Declaration`]: every
//! [`Host`] resolved, with the modules and packages its imports name, the
//! [`file::File`]s they manage, each secret rekeyed under the host's seed, its users, and the
//! [`role::Roles`] it holds; and every [`darwin::Host`], which holds the same of its imports and
//! neither an id nor a role. [`directory`] reads the infra directory as the store holds it.
//!
//! # Examples
//!
//! Every `belmont` verb opens its declaration so, resolving only what `cluster.lock` lacks:
//!
//! ```no_run
//! use std::collections::BTreeSet;
//!
//! use identity::{Root, Seed};
//! use lock::{Manifest, Pin};
//!
//! # async fn open() -> lock::Result<()> {
//! let root = Seed::<Root>::load("root.seed")?;
//! let declaration = Manifest::open("infra/clusters/dev")?
//!     .lock(&root, &BTreeSet::new(), async |_, reference| Pin::resolve(reference).await)
//!     .await?;
//! # Ok(())
//! # }
//! ```

pub mod darwin;
mod declaration;
mod error;
pub mod file;
mod host;
mod manifest;
mod resolution;
pub mod role;
mod secret;
mod tree;

pub use declaration::Declaration;
pub use error::{Error, Result};
pub use host::{Host, UserName};
pub use manifest::{CLUSTERS, Manifest};
pub use resolution::{Pin, PinName};
pub use secret::Secret;
pub use tree::directory;
