//! `locket:pin@1`: what `blob` keeps.
//!
//! `blob` handles this package beside [`blob`](crate::blob), as a capability of its own: a
//! component that reads and adds content cannot remove another's. `log` holds it, and pins each
//! blob the newest event of a key names.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::Hash;

/// A request of `blob`'s pins. Gets `()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request {
    /// Keeps the blob of each hash until it is unpinned.
    Pin(Vec<Hash>),
    /// Lets `blob` remove the blob of each hash.
    Unpin(Vec<Hash>),
}

impl crate::Request for Request {
    const PACKAGE: &'static str = "locket:pin@1";
    type Response = ();
}
