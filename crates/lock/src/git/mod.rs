//! Git, inside lock: the repository an operator commits from and a builder fetches into, the
//! commit's assembly and signature, fetch and push over SSH, and a verified commit, whose tree
//! exports to a directory.

use std::sync::atomic::AtomicBool;

mod commit;
mod export;
mod fetch;
mod push;
mod repository;
mod ssh;

pub use commit::Commit;
pub use repository::{Repository, Revision};

/// The interrupt flag gix's long operations poll, which stays clear: an operation ends by its own
/// completion or its session's deadline.
pub(crate) static UNINTERRUPTED: AtomicBool = AtomicBool::new(false);
