//! A blob store over iroh-blobs, on a host's endpoint.
//!
//! [`Store`] is an iroh-blobs store served on [`ALPN`], with what a host adds: a fetch bounded by
//! the disk, what each consumer keeps under its [`log::Prefix`], and a wait for a peer to hold
//! content. Blobs move by pull alone. What a blob means is its consumer's: a nix closure's layout
//! is the `closure` crate's.
//!
//! # What a store keeps
//!
//! Each consumer's record lists the contents it keeps: a blob of the store under the tag
//! `<prefix>/`, which [`Store::tag`] replaces and [`Store::tagged`] reads. Kept content is held
//! whole on the store's disk. The record's tag holds the record alone; iroh-blobs' collector,
//! which deletes every blob no tag or temporary tag holds, asks the store for the rest, and the
//! store answers with every blob the records reach. A reader holds what it reads by
//! [`Store::hold`], a temporary tag the collector also spares.

mod error;
mod gc;
mod kept;
mod serving;
mod store;
mod tags;

pub use error::{Error, Result};
pub use store::Store;
pub use tags::{Authorizer, TAG, Tags};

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
