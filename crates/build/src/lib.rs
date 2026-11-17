//! build: a declaration in the store becomes each host's system, and a system becomes a disk.
//!
//! The chain runs [`lock::Declaration`] → [`Cluster`] → [`nix::Derivation`] → [`nix::System`] or
//! [`Image`] → [`Disk`], each value made only by the step before it. [`Cluster::new`] opens the
//! declaration of a cluster in a directory of the store, a [`nix::Tree`], and names belmont by the
//! declaration's pin.
//!
//! nix reads the tree, the pinned belmont, and the host's [`Input`], which Rust resolves and
//! passes as TOML on standard input. One constant expression applies belmont's `lib.compose` to
//! the input and the tree, and the host's module renders the same input into the closure for the
//! host's process. [`Cluster::system`] evaluates a host's system, whose toplevel's store path
//! identifies it before it is built; [`Cluster::image`] evaluates its disk image,
//! [`Cluster::generic_image`] the image of the system that composes no host, and
//! [`Cluster::boot_image`] the one a new machine for a host boots. Building an image reads where
//! its ESP sits, [`Image::stamp`] copies it with a host's credential into a [`Disk`], and
//! [`Disk::pack`] writes the disk as GCE imports one.
//!
//! The belmont a declaration pins evaluates it. [`Cluster::evaluate`] is that belmont's half: the
//! [`Evaluation`] of each system a builder builds. [`Evaluator`] is the builder's half: the
//! pinned `belmont-nixos`, built and run, its lines read back. The `evaluation` contract between
//! the two is fixed across versions.
//!
//! # Examples
//!
//! `belmont build <host>`: a new machine's image, stamped with its credential.
//!
//! ```no_run
//! use build::Cluster;
//! use identity::{Name, Root, Seed};
//!
//! # async fn first(
//! #     cluster: &Cluster,
//! #     root: &Seed<Root>,
//! #     name: &Name,
//! #     daemon: &mut nix::Daemon,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! let host = cluster.declaration().host(name)?;
//! let image = cluster
//!     .boot_image(host)
//!     .await?
//!     .build(daemon, std::path::Path::new("result"))
//!     .await?;
//! let credential = cluster.declaration().credential(root, host)?;
//! let path = format!("{name}.raw");
//! tokio::task::spawn_blocking(move || image.stamp(&credential, path)).await??;
//! # Ok(())
//! # }
//! ```

mod cluster;
mod error;
mod evaluation;
mod image;
mod input;

pub use cluster::Cluster;
pub use error::{Error, Result};
pub use evaluation::{Evaluation, Evaluator};
pub use image::{Disk, Image};
pub use input::{Input, Roles};
