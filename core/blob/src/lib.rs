//! A blob store over iroh-blobs, on a host's endpoint.
//!
//! [`Store`] is an iroh-blobs store served on [`ALPN`], with what a host adds: a fetch bounded by
//! the disk, the keeping of what the log names, and a wait for a peer to hold content. Blobs move
//! by pull alone. What a blob means is its consumer's: a nix closure's layout is the `closure`
//! crate's.
//!
//! # What a store keeps
//!
//! A blob is kept while the log names it. An entry names one where its topic has the segment
//! [`SEGMENT`], `<prefix>/blobs/<name>`, and its value is a [`Content`], a hash and its format;
//! the core's records name the closures the core keeps. A store host folds what the log names
//! into a [`Kept`] and keeps exactly that ([`Store::keep`]): one iroh-blobs tag per name, which
//! holds a hash sequence with every blob it lists, and iroh-blobs' own collector deletes every
//! blob no tag or temporary tag holds. A blob added and not yet named is held for a bounded time
//! ([`Store::keep_unnamed`]), and a reader holds what it reads ([`Store::hold`]).

mod error;
mod kept;
mod serving;
mod store;

pub use error::{Error, Result};
pub use kept::{Content, Kept, SEGMENT};
pub use store::{Store, UNNAMED};

/// The ALPN the store is served on: iroh-blobs' own protocol, `iroh_blobs::ALPN`.
pub const ALPN: net::Alpn = net::Alpn::from_static("/iroh-bytes/4");

#[cfg(test)]
mod tests {
    // The store's ALPN is iroh-blobs' own.
    #[test]
    fn alpn_is_iroh_blobs() {
        assert_eq!(super::ALPN.as_bytes(), iroh_blobs::ALPN);
    }
}
