//! lock: the one reader of what an operator declares.
//!
//! A cluster is `clusters/<name>/cluster.toml`, the [`Manifest`] an operator writes, and
//! `clusters/<name>/cluster.lock`, the [`Lock`] of its resolutions: a [`Pin`] for each flake
//! reference it names, the ids of the cluster and its hosts, and the [`Home`] the directory was
//! locked from. [`Declaration::open`] reads both, holds them to each other, and resolves every
//! [`Host`]: the modules and packages its selections name, the [`placement::File`]s they place, its
//! [`User`]s, the [`App`]s it runs, and the [`role::Inputs`] of each [`role::Role`] it holds.
//!
//! Authoring runs under the root seed. [`Intake::write`] seals a plaintext under the root at its
//! source; [`Manifest::lock`] resolves each pin `cluster.lock` lacks, opens each intake and seals
//! one copy per receiving host, seals the cluster seed's purpose keys to the hosts that read them,
//! derives every id and writes `cluster.lock`. [`directory`] reads the infra directory as the
//! store holds it.
//!
//! # Examples
//!
//! The operator's `belmont lock`:
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use lock::{Manifest, Pin};
//!
//! # async fn lock(belmont: impl Fn(&nix::FlakeRef) -> Pin) -> lock::Result<()> {
//! let root = Seed::<Root>::load("root.seed")?;
//! let manifest = Manifest::open("infra/clusters/dev")?;
//! let belmont = belmont(manifest.belmont());
//! let declaration = manifest.lock(&root, belmont, None, Pin::resolve).await?;
//! let directory = lock::directory("infra")?;
//! # Ok(())
//! # }
//! ```

mod app;
mod declaration;
mod error;
mod host;
mod intake;
mod manifest;
pub mod placement;
mod resolution;
pub mod role;
mod tree;

pub use app::App;
pub use declaration::Declaration;
pub use error::{Error, Result};
pub use host::{Cloud, Gcp, Host, Location, User, UserName};
pub use intake::Intake;
pub use manifest::{CLUSTERS, Manifest};
pub use resolution::{Home, Lock, Pin};
pub use tree::directory;
