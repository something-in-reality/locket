//! A blob store over iroh-blobs, on a host's endpoint.
//!
//! [`Store`] is an iroh-blobs store served on [`ALPN`], with what a host adds: a fetch bounded by
//! the disk, per-consumer tags under a [`Prefix`], and a wait for a peer to hold content. Blobs
//! move by pull alone. What a blob means is its consumer's: a nix closure's layout is the
//! `closure` crate's.

mod error;
mod prefix;
mod serving;
mod store;

pub use error::{Error, Result};
/// The ALPN the store is served on: iroh-blobs' own protocol.
pub use iroh_blobs::ALPN;
pub use prefix::Prefix;
pub use store::Store;
