//! build: a declaration in the store becomes each host's system, and a system becomes a disk.
//!
//! The chain runs [`lock::Declaration`] → [`Cluster`] → [`nix::Derivation`] → [`nix::System`] or
//! [`Image`], each value made only by the step before it. A host's system is a [`nix::System`] for
//! either class, NixOS or darwin. [`Cluster::new`] derives the cluster's `flake.nix` from the
//! inputs `[cluster]` and the fragments its hosts import state, has nix lock it into `flake.lock`
//! beside `cluster.toml`, the [`Update`] it is given naming the inputs nix locks again, and adds
//! the infra directory the declaration was read with and the flake to the store, each a
//! [`nix::Tree`].
//!
//! nix reads the infra tree, the cluster's flake, and the host's configuration, which Rust
//! resolves and passes as TOML on standard input. One constant expression applies the flake's
//! belmont's `lib.compose` to the configuration, the tree and the flake's locked inputs, and a
//! NixOS host's module writes the configuration's `process` table into the closure for the host's
//! process. [`Cluster::system`] evaluates a host's system, whose toplevel's store path identifies
//! it before it is built; [`Cluster::image`] evaluates a NixOS host's disk image,
//! [`Cluster::base_image`] the image of the system that composes no host, and
//! [`Cluster::boot_image`] the one a new machine for a host boots, which [`boots_own_image`]
//! decides. [`Cluster::new`] records in `cluster.lock` the state version of each host new to it,
//! which it evaluates from the locked flake, and every configuration carries its host's. [`builder`] is the builder of a NixOS host's system. [`disk`] is where a guest's disk
//! sits on its hypervisor. Building an image reads where its ESP sits, and [`Image::stamp`]
//! copies it with a host's credential.
//!
//! `belmont apply` and `belmont build` evaluate through one [`Cluster`], so a system's derivation
//! is the same whichever of them evaluates it.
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
//! #     cluster: &Cluster<'_>,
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

mod builder;
mod cluster;
mod configuration;
mod error;
mod flake;
mod image;

pub use builder::{boots_own_image, builder};
pub use cluster::Cluster;
pub use configuration::disk;
pub use error::{Error, Result};
pub use flake::{FLAKE, FLAKE_LOCK, InputName, Update};
pub use image::Image;
