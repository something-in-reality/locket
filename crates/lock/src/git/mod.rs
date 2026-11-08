//! Git, inside lock: the repository an operator commits from and a builder fetches into, the
//! commit's assembly and signature, fetch and push over SSH, and a verified commit, whose tree
//! reads as nix's store models one.

use std::sync::atomic::AtomicBool;

use tokio::task::JoinError;

mod commit;
mod fetch;
mod push;
mod repository;
mod ssh;
mod tree;

pub use commit::Commit;
pub use repository::{Repository, Revision};

/// The interrupt flag gix's long operations poll, which stays clear: an operation ends by its own
/// completion or its session's deadline.
pub(crate) static UNINTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Returns a task's output, resuming the task's panic as its own.
pub(crate) fn joined<T>(result: Result<T, JoinError>) -> T {
    result.unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
}
