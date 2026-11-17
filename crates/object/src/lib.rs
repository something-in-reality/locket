//! object: closures in the object store, each one iroh-blobs hash sequence.
//!
//! A [`Closure`] is the hash of a hash sequence whose first blob is the closure's metadata, what
//! the store records of each of its paths: the store path, its NAR's hash and size, and the paths
//! it refers to, each path after the paths it refers to. One NAR blob per path follows, in the
//! same order. BLAKE3 verifies every blob against the closure's hash as it streams, so a closure's
//! hash, named in a record, pins every byte of the store path it closes over: a system, or the
//! declaration's directory.
//!
//! [`Closure::install`] adds a closure to the store nix's daemon holds: each path the store lacks,
//! from its NAR, streamed from a provider, in order, which the daemon holds to the NAR's hash and
//! size.
//!
//! Blobs move by pull alone. The `server` feature holds closures: [`server::Store`], on disk or in
//! memory, adds a closure from nix's store, keeps exactly the closures it is given under tags,
//! fetches the ones it lacks from their providers, refusing a closure the disk lacks room for,
//! observes when a peer holds one, installs one from itself, and serves them as an iroh protocol
//! handler, on [`ALPN`], refusing every push.

mod closure;
mod error;
#[cfg(feature = "server")]
pub mod server;

pub use closure::Closure;
pub use error::{Error, Result};
/// The ALPN closures are served on: iroh-blobs' own protocol.
pub use iroh_blobs::ALPN;
