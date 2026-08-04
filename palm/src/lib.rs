//! palm — the operator's tool over a cluster-data repo: parse the
//! declaration, author the lock, and act on the cluster it describes. The
//! pure core is `manifest` (what a human writes) → `resolve` (the one reader
//! that walks the three roots) → [`protocol::lock`] (what Nix reads);
//! everything else is the impure edge — the seal, git, the cloud, the mesh,
//! and the store edge the `builder` crate owns. Modules are declared in
//! dependency order: each uses only those above it.

pub mod manifest;
pub mod seed;
pub mod tree;

pub mod check;
pub mod resolve;

pub mod secrets;

pub mod cloud;
pub mod dial;
pub mod repo;

pub mod apply;
pub mod build;
pub mod release;
pub mod status;

pub use manifest::Manifest;
pub use seed::Seed;
