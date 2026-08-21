//! secrets: the symmetric envelope over the seed hierarchy. A `.secret` file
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
//!
//! # Examples
//!
//! Rewrapping one intake for its audience, and the host opening its own blob:
//!
//! ```
//! use std::collections::BTreeSet;
//!
//! use identity::{Cluster, Name, Seed};
//! use secrets::{open, rewrap};
//!
//! const SRC: &str = "users/dyl/home/.netrc.secret";
//!
//! let cluster = Seed::<Cluster>::generate();
//! let audience = BTreeSet::from(["dev-3".parse::<Name>()?]);
//! let blobs = rewrap(&cluster, SRC, &audience, b"hunter2");
//!
//! let host = audience.first().unwrap();
//! let key = cluster.child(host).secret_key();
//! let plaintext = open(&key, SRC.as_bytes(), blobs[host].as_bytes())?;
//! assert_eq!(plaintext.as_slice(), b"hunter2");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod cache;
mod envelope;
mod error;
mod rewrap;

pub use cache::Cache;
pub use envelope::{open, seal};
pub use error::{Error, Result};
pub use rewrap::{Blob, rewrap};
