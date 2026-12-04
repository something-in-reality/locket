//! A nix closure in the blob store, as one iroh-blobs hash sequence.
//!
//! A `control::Closure` is the hash of a hash sequence: first the closure's metadata, the
//! [`PathInfo`](nix::PathInfo) of each path, each after its references; then one NAR blob per path,
//! in the same order. BLAKE3 verifies every blob against that hash as it streams, so a closure's
//! hash in a record pins every byte of the closure.
//!
//! [`add`] adds a store path's closure to a [`blob::Store`] from nix's store; [`install`] adds a
//! closure to nix's store. A closure is iroh-blobs content by `control::Closure::content`, which
//! a store host keeps while a record names it.
//!
//! The crate joins `blob`, which knows blobs and hash sequences alone, and `nix`, which knows
//! stores alone. It alone reads a closure's layout.

mod closure;
mod error;

pub use closure::{add, install};
pub use error::{Error, Result};
