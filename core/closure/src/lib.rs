//! A nix closure in the blob store, as one iroh-blobs hash sequence.
//!
//! A `control::Closure` is the hash of a hash sequence: the closure's metadata, the
//! [`PathInfo`](nix::PathInfo) of each path after its references, then one NAR blob per path in
//! the same order. BLAKE3 verifies every blob against that hash as it streams, so a record that
//! names a closure pins every byte of it.
//!
//! [`add`] adds a store path's closure from nix's store to a [`blob::Store`]; [`install`] adds a
//! closure from the blob store or a provider to nix's store. A store host keeps a closure's
//! content, `control::Closure::content`, while a record names it.
//!
//! The crate alone reads a closure's layout, joining `blob`, which knows blobs and hash
//! sequences, and `nix`, which knows stores.

mod closure;
mod error;

pub use closure::{add, install};
pub use error::{Error, Result};
