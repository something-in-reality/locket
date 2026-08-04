//! palm — the operator's tool over a cluster-data repo: parse the
//! declaration, author the lock, and act on the cluster it describes. The
//! pure core is `manifest` (what an operator writes) → `resolve` (the reader
//! that walks the three roots) → [`protocol::lock`] (what Nix reads);
//! everything else is the impure edge — the seal, git, the cloud, the mesh,
//! and the store edge the `builder` crate owns. Identity is the `identity`
//! crate's: every verb takes the root seed and mints the cluster it names.
//! Modules are declared in dependency order: each uses only those above it.

pub mod manifest;
pub mod tree;

pub mod check;
pub mod resolve;

pub mod secrets;

pub mod cloud;
pub mod dial;
pub mod repo;

pub mod apply;
pub mod build;
pub mod status;

pub use manifest::Manifest;
