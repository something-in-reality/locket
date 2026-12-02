//! [`PathInfo`], what a copy of a store path carries.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// A store path and the part of its store record that a copy carries.
///
/// [`Daemon::query_path_info`](crate::Daemon::query_path_info) reads one;
/// [`Daemon::add_to_store_nar`](crate::Daemon::add_to_store_nar) adds the path it describes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PathInfo {
    /// The path.
    pub store_path: StorePath,
    /// The SHA-256 hash of its NAR.
    pub nar_hash: NarHash,
    /// The length of its NAR, in bytes.
    pub nar_size: u64,
    /// The paths it refers to, itself included if it refers to itself.
    pub references: BTreeSet<StorePath>,
}
