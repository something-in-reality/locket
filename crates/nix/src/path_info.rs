//! [`PathInfo`]: what the store records of a path, the part a copy of the path carries.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// A store path and what the store records of it that a copy carries: its NAR's hash and size,
/// and the paths it refers to.
///
/// [`Daemon::query_path_info`](crate::Daemon::query_path_info) reads one, and
/// [`Daemon::add_to_store_nar`](crate::Daemon::add_to_store_nar) adds the path it describes from
/// its NAR, which the daemon holds to the hash and size.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PathInfo {
    /// The path.
    pub store_path: StorePath,
    /// The SHA-256 hash of its NAR. Public for `tests/daemon.rs`.
    pub nar_hash: NarHash,
    /// The length of its NAR, in bytes. Public for `tests/daemon.rs`.
    pub nar_size: u64,
    /// The paths it refers to, itself among them when it refers to itself. Public for
    /// `tests/daemon.rs`.
    pub references: BTreeSet<StorePath>,
}
