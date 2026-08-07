//! secrets — the symmetric envelope over the seed hierarchy. A `.secret` file
//! is sealed in place under `Seed<Root>::secret_key()` at intake; authoring
//! the lock opens it and [`rewrap`]s it into one blob per host in its
//! audience, each under that host's own derived key. There is no public
//! sealing key and no recipient list: one blob, one opener, and the lock
//! alone says who a blob was sealed for.
//!
//! The crate is the envelope ([`seal`], [`open`]), the rewrap and its
//! content-addressed [`Blob`], and the pool [`Cache`] a host holds its
//! fetched blobs in. Reading files, committing blobs and folding the log
//! belong to the verbs and the daemon that call these.

mod cache;
mod envelope;
mod rewrap;

pub use cache::Cache;
pub use envelope::{open, seal};
pub use rewrap::{Blob, path, rewrap};
