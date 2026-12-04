//! A nix closure in the blob store, as one iroh-blobs hash sequence.
//!
//! A `protocol::Closure` is the hash of a hash sequence: first the closure's metadata, the
//! [`PathInfo`](nix::PathInfo) of each path, each after its references; then one NAR blob per path,
//! in the same order. BLAKE3 verifies every blob against that hash as it streams, so a closure's
//! hash in a record pins every byte of the closure.
//!
//! [`add`] adds a store path's closure to an [`object::Store`] from nix's store; [`install`] adds a
//! closure to nix's store; [`content`] is a closure as iroh-blobs addresses it, and [`from_hash`]
//! its inverse.
//!
//! The crate joins `object`, which knows blobs and hash sequences alone, and `nix`, which knows
//! stores alone. It alone reads a closure's hash as a hash sequence.

mod closure;
mod error;

pub use closure::{add, content, from_hash, install};
pub use error::{Error, Result};
