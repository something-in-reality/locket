//! closure: a nix closure in the blob store, one iroh-blobs hash sequence, and its installation
//! into nix's store.
//!
//! A `protocol::Closure` is the hash of a hash sequence whose first blob is the closure's
//! metadata, what the store records of each of its paths: the store path, its NAR's hash and
//! size, and the paths it refers to, each path after the paths it refers to. One NAR blob per
//! path follows, in the same order. BLAKE3 verifies every blob against the closure's hash as it streams, so a closure's
//! hash, named in a record, pins every byte of the store path it closes over: a system, or a
//! system's derivation.
//!
//! [`add`] adds the closure of a store path to an [`object::Store`] from the store nix's daemon
//! holds. [`install`] adds a closure to the store a daemon holds: each path the store lacks, from
//! its NAR, in order, which the daemon holds to the NAR's hash and size. It reads the blobs from
//! a host's own blob store when the host holds one, and streams them from a provider otherwise.
//! [`content`] is a closure as iroh-blobs addresses it, by which a blob store
//! tags, fetches and awaits one.
//!
//! The crate is a consumer of `object`, which knows blobs and hash sequences alone, and of `nix`,
//! which knows stores alone. A record names a closure by `protocol`'s plain hash, and this crate
//! alone reads that hash as a hash sequence.

mod closure;
mod error;

pub use closure::{add, content, install};
pub use error::{Error, Result};
