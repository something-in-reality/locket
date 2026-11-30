//! lock: the one reader of a cluster's declaration.
//!
//! A cluster is `clusters/<name>/cluster.toml`, the [`Manifest`] its owner writes, and
//! `clusters/<name>/cluster.lock`, its resolutions: a [`Pin`] for each input it names, by its
//! [`InputName`], the id of the cluster, the id of the log's host, and its relay.
//!
//! Everything runs under the root seed. [`Secret::write`] seals a plaintext under the root at its
//! source. [`Manifest::lock`] reads the inputs the declaration names, `[cluster]`'s and those its
//! fragments state, resolves each pin `cluster.lock` lacks or the caller's [`Update`] names,
//! derives every id, writes `cluster.lock` when it changed, and returns the [`Declaration`]: every
//! [`Host`] of either [`Class`] resolved, with the modules, packages and inputs its imports name,
//! the [`protocol::process::File`]s they manage, each secret rekeyed under the host's seed, its
//! users, and the hypervisor it runs on as a [`Guest`]. The declaration's topology holds every
//! host and its roles. [`directory`] reads the infra directory as the store holds it.
//!
//! # Examples
//!
//! Every `belmont` verb opens its declaration so, resolving only what `cluster.lock` lacks:
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use lock::{Manifest, Pin, Update};
//!
//! # async fn open() -> lock::Result<()> {
//! let root = Seed::<Root>::load("root.seed")?;
//! let declaration = Manifest::open("infra/clusters/dev")?
//!     .lock(&root, &Update::default(), async |_, reference| Pin::resolve(reference).await)
//!     .await?;
//! # Ok(())
//! # }
//! ```

mod declaration;
mod error;
mod file;
mod host;
mod input;
mod manifest;
mod resolution;
mod secret;
mod tree;

pub use declaration::Declaration;
pub use error::{Error, Result};
pub use host::{Class, Guest, Host};
pub use manifest::{CLUSTERS, Manifest};
pub use resolution::{InputName, Pin, Update};
pub use secret::Secret;
pub use tree::directory;
