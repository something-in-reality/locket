//! lock: the one reader of what an operator declares.
//!
//! A cluster is `clusters/<name>/cluster.toml`, the [`Manifest`] an operator writes, and
//! `clusters/<name>/cluster.lock`, the [`Lock`] of its resolutions: a [`Pin`] for each flake
//! reference it names, the ids of the cluster and its hosts, and the id of the log's host.
//!
//! Everything runs under the root seed. [`Intake::write`] seals a plaintext under the root at its
//! source. [`Manifest::lock`] resolves each pin `cluster.lock` lacks or the caller names, derives
//! every id, writes `cluster.lock` when it changed, and returns the [`Declaration`]: every
//! [`Host`] resolved, with the modules and packages its selections name, the
//! [`placement::File`]s they place, each secret sealed under the host's seed, its users, and the
//! [`role::Roles`] it holds. [`directory`] reads the infra directory as the store holds it.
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

mod declaration;
mod error;
mod host;
mod intake;
mod manifest;
pub mod placement;
mod resolution;
pub mod role;
mod tree;

pub use declaration::Declaration;
pub use error::{Error, Result};
pub use host::{Host, UserName};
pub use intake::Intake;
pub use manifest::{CLUSTERS, Manifest};
pub use resolution::{Lock, Pin, PinName};
pub use tree::directory;
