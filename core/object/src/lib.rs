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
//! whole on the store's disk, or, with a bucket, on its disk or in its bucket. The record's
//! tag holds the record alone; iroh-blobs' collector, which deletes every blob no tag or
//! temporary tag holds, asks the store for the rest, and the store answers with every blob the
//! records reach. A reader holds what it reads by [`Store::hold`], a temporary tag the collector
//! also spares.
//!
//! # The bucket
//!
//! An on-disk store may be backed by a [`Bucket`], any [`object_store::ObjectStore`]: the system
//! of record, holding every blob the store keeps, of which the store's disk is a cache. A store
//! host running in the Google Cloud project the locket's `[locket] bucket` names is backed by the
//! locket's bucket there, which [`Bucket::open`] opens from its URL, `gs://<bucket>`,
//! authenticated as the instance's service account through the metadata server; every other
//! store has none, and its disk is the backing store. Only a store with a bucket reaches it:
//! other hosts fetch from store hosts over iroh.
//!
//! - **Keys.** Each blob is the object `blobs/<hash>`, its BLAKE3 in hex. Writes are
//!   create-only, and an object already there counts as written. A blob of one 8 MiB part is
//!   written by one request; a larger one streams up in parts, and since object_store's
//!   multipart upload has no create-only mode, it is written only when the bucket answers it
//!   absent. Objects stream down. No blob is held whole in memory, and no size is bounded.
//! - **Uploads.** Writes are write-behind: a blob is uploaded after the store holds it on its
//!   disk. What the store keeps, each hash sequence with every blob it lists, is uploaded. No
//!   record of what is uploaded is kept: the store lists `blobs/` at its start and uploads what
//!   it keeps and the listing lacks; after it, it uploads content as [`Store::tag`] newly keeps
//!   it, and each blob as [`Store::fetch`] writes it. A transient failure is tried again after a
//!   wait doubling from a second to an hour, held in memory alone, and logged at `warn`, naming
//!   the content, once the wait is an hour.
//! - **Reads.** A blob the store lacks is read through from the bucket: streamed into the store,
//!   which hashes it as it imports it, and kept only if its BLAKE3 is its key. [`Store::hold`]
//!   restores what the bucket holds of its content before it asks the providers for the rest;
//!   [`Store::fetch`] leaves in the bucket what it holds there. A peer's get, get-many or
//!   observe request is admitted through iroh-blobs' provider events, whose intercepted request
//!   iroh-blobs serves only once answered: the store restores what it lacks of the blobs asked
//!   for, holds them until the request ends, and then admits it. A restore is bounded as a
//!   whole, by 5 minutes and a second for every MiB of the blob; one that fails or passes its
//!   bound ends its import, leaving the store no entry of the blob.
//! - **Completion.** An observe request is admitted once the bucket holds its blob, so
//!   [`Store::await_completion`] of a peer with a bucket returns once the content is in the
//!   bucket, the system of record, and of a peer without one once it is whole on its disk. Of
//!   the store's own endpoint, it answers from the store by the same rule.
//! - **The disk.** A blob is evicted from the disk only once the bucket is known to hold it:
//!   listed at the store's start, or uploaded or restored since. Every 5 seconds the collector
//!   passes; while free space is under [`Bucket::min_free`] and the bytes being written or
//!   waited for, it evicts blobs the bucket holds that no reader holds, least recently read
//!   first, and no record's hash sequence, until free space would be that and `min_free` again.
//!   The order of reads is the process's: after a restart every blob is as old as the others. A
//!   blob is written once the disk has room for it above `min_free`, so content larger than the
//!   disk flows through it blob by blob; a blob that cannot fit is refused.
//! - **Deletion.** None: the bucket only grows. A store's records are its disk's, which a store
//!   host that lost its disk, restarted or lags the log does not yet hold, so no store deletes by
//!   them. The bucket's soft delete keeps an object deleted by other means restorable.
//!
//! A blob is written whole to the disk before it is uploaded, so a single blob larger than the
//! room above `min_free` cannot flow through.

mod bucket;
mod cache;
mod error;
mod kept;
mod serving;
mod store;
mod tags;

pub use bucket::Bucket;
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
