//! object: closures in the object store, each one iroh-blobs hash sequence.
//!
//! A [`Closure`] is the hash of a hash sequence whose first blob is the closure's metadata, what
//! the store records of each of its paths: the store path, its NAR's hash and size, and the paths
//! it refers to, each path after the paths it refers to. One NAR blob per path follows, in the
//! same order. BLAKE3 verifies every blob against the closure's hash as it streams, so a closure's
//! hash, named in a `Deploy`, pins every byte of the system.
//!
//! [`Closure::install`] adds a closure to the store nix's daemon holds: each path the store lacks,
//! from its NAR, fetched from an object host, in order, which the daemon holds to the NAR's hash
//! and size.
//!
//! The `server` feature holds closures: [`server::Store`] adds a system's closure from the store,
//! keeps exactly the closures it is given, fetches the ones it lacks from other holders, refusing a
//! closure the disk lacks room for, and serves them as an iroh protocol handler, on [`ALPN`].

mod closure;
mod error;
#[cfg(feature = "server")]
pub mod server;

pub use closure::Closure;
pub use error::{Error, Result};
/// The ALPN closures are served on: iroh-blobs' own protocol.
pub use iroh_blobs::ALPN;
