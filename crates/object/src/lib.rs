//! A blob store over iroh-blobs, on a host's endpoint.
//!
//! [`Store`] is an iroh-blobs store served on [`ALPN`], with what a host adds: a fetch bounded by
//! the disk, per-consumer tags under a [`Prefix`], and a wait for a peer to hold content. Blobs
//! move by pull alone. What a blob means is its consumer's: a nix closure's layout is the
//! `closure` crate's.
//!
//! # The archive
//!
//! An on-disk store may have an archive: a bucket, any [`object_store::ObjectStore`], that holds
//! every blob the store keeps, so the store's disk is a copy that can be lost. A store host of a
//! Google Cloud project archives in its project's bucket, which [`bucket`] opens from its URL,
//! `gs://<bucket>`, authenticated as the instance's service account through the metadata server;
//! every other store has none, and its store is the same with none. Only a store with an archive
//! reaches the bucket: other hosts fetch from store hosts over iroh as before.
//!
//! - **Keys.** Each blob is the object `blobs/<hash>`, its BLAKE3 in hex. Writes are
//!   create-only, and an object already there counts as written. A blob of one 8 MiB part is
//!   written by one request; a larger one streams up in parts, and since object_store's
//!   multipart upload has no create-only mode, it is written only when the bucket answers it
//!   absent. Objects stream down. No blob is held whole in memory, and no size is bounded.
//! - **Uploads.** What the store keeps is what its tags reach, each hash sequence with every
//!   blob it lists. No record of what is uploaded is kept: the store lists `blobs/` at its start
//!   and hourly, and uploads what its tags reach and the listing lacks; between listings it
//!   uploads content as [`Store::tag`] newly tags it and as [`Store::fetch`] completes it.
//! - **Restores.** A blob the store lacks is restored from the bucket: streamed into the store,
//!   which hashes it as it imports it, and kept only if its BLAKE3 is its key. [`Store::fetch`]
//!   restores what the bucket holds of its content before it asks the providers for the rest.
//!   A peer's get or get-many request is admitted through iroh-blobs' provider events, whose
//!   intercepted request iroh-blobs serves only once answered: the store restores what it lacks
//!   of the blobs asked for, holds them until the request ends, and then admits it.
//! - **Deletion.** What tags keep is what the bucket keeps. An object of `blobs/` that no tag of
//!   the store reaches is deleted once it has gone unreached for a day, as this process has
//!   seen it at each hourly listing. The day covers another store host whose tags lag the
//!   log's, and a store whose disk was lost being tagged again. Each store host sharing the
//!   bucket uploads again, at its next listing, what its own tags reach and another deleted. While
//!   a tag names a hash sequence neither the store nor the bucket holds, the blobs it lists are
//!   unknown and nothing is deleted.
//! - **Disk.** A restore is bounded by the disk as a fetch is. Every kept blob stays on the
//!   disk: dropping kept blobs under disk pressure is not built.

mod archive;
mod error;
mod prefix;
mod serving;
mod store;

pub use archive::bucket;
pub use error::{Error, Result};
/// The ALPN the store is served on: iroh-blobs' own protocol.
pub use iroh_blobs::ALPN;
pub use prefix::Prefix;
pub use store::Store;
