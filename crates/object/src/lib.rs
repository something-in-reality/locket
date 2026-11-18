//! object: a blob store over iroh-blobs, on a host's endpoint.
//!
//! [`Store`] is one iroh-blobs store, on disk or in memory, served as an iroh protocol handler on
//! [`ALPN`]. It dereferences to [`iroh_blobs::api::Store`], so a consumer adds bytes, a stream or
//! a file, reads and exports a blob, and sets its own tags through iroh-blobs' API, and names
//! content as iroh-blobs does: a [`Hash`](iroh_blobs::Hash) for a blob, a
//! [`HashAndFormat`](iroh_blobs::HashAndFormat) for a hash sequence.
//!
//! The store adds what a host needs beside that API. [`Store::fetch`] downloads content the store
//! lacks with iroh-blobs' downloader, from each provider in turn, refusing content the disk lacks
//! room for. [`Store::tag`] holds exactly the content one consumer names under that consumer's
//! [`Prefix`], one segment of a tag's name, so each consumer keeps its own content, reaches no
//! other consumer's tags, and the collector takes what no consumer holds.
//! [`Store::await_completion`] returns once a peer holds content.
//!
//! Blobs move by pull alone: the store refuses every push. BLAKE3 verifies every blob as it
//! streams. What a blob means is its consumer's: a nix closure's layout is the `closure` crate's.

mod error;
mod prefix;
mod store;

pub use error::{Error, Result};
/// The ALPN the store is served on: iroh-blobs' own protocol.
pub use iroh_blobs::ALPN;
pub use prefix::Prefix;
pub use store::Store;
